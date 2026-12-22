//! Runs a caller's JavaScript in a page.
use super::*;

pub(super) fn content_world(
    name: Option<&str>,
    mtm: MainThreadMarker,
) -> Result<Retained<WKContentWorld>, &'static str> {
    Ok(match name {
        None => unsafe { WKContentWorld::defaultClientWorld(mtm) },
        Some("page") => unsafe { WKContentWorld::pageWorld(mtm) },
        // WebKit keeps a named world's globals only while the instance lives, so the
        // helper retains every world it hands out (bounded like the desktop's contexts).
        Some(name) if protocol::allowed_world(name) => WORLDS.with(|worlds| {
            let mut worlds = worlds.borrow_mut();
            if let Some(world) = worlds.get(name) {
                return Ok(world.clone());
            }
            if worlds.len() >= 256 {
                return Err("Content world limit exceeded.");
            }
            let world = unsafe { WKContentWorld::worldWithName(&NSString::from_str(name), mtm) };
            worlds.insert(name.to_string(), world.clone());
            Ok(world)
        })?,
        Some(_) => return Err("Invalid content world."),
    })
}

pub(super) fn evaluate(
    view: &View,
    id: u64,
    program: evaluation::Evaluation,
    frame: Option<&WKFrameInfo>,
    world: &WKContentWorld,
) {
    let evaluation = Evaluation {
        webview: view.webview.clone(),
        id,
        expression: Rc::from(program.expression),
        guard: program.guard.map(Rc::from),
        then: program.then.map(Rc::from),
        frame: frame.map(|frame| frame.retain()),
        world: world.retain(),
    };
    evaluation.run(EvaluationStage::Eval, None);
}

/// `eval` keeps CDP's statement semantics and awaits promises. A page whose CSP refuses
/// it gets the expression compiled into the body instead, then a plain script for a
/// statement list (its value then goes through `then` in a second call); WebKit runs
/// all of them without consulting the page's CSP, like CDP does.
#[derive(Clone, Copy)]
pub(super) enum EvaluationStage {
    Eval,
    Expression,
    Script,
    Then,
}

#[derive(Clone)]
pub(super) struct Evaluation {
    webview: Retained<WKWebView>,
    id: u64,
    expression: Rc<str>,
    guard: Option<Rc<str>>,
    then: Option<Rc<str>>,
    frame: Option<Retained<WKFrameInfo>>,
    world: Retained<WKContentWorld>,
}

impl Evaluation {
    pub(super) fn program(&self) -> evaluation::Evaluation<'_> {
        evaluation::Evaluation {
            expression: &self.expression,
            guard: self.guard.as_deref(),
            then: self.then.as_deref(),
        }
    }

    /// `input` is the script's completion value for the `Then` stage.
    pub(super) fn run(&self, stage: EvaluationStage, input: Option<&AnyObject>) {
        let evaluation = self.clone();
        let completion = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            evaluation.complete(stage, unsafe { result.as_ref() }, unsafe { error.as_ref() });
        });
        let program = self.program();
        let (body, arguments) = match stage {
            EvaluationStage::Script => {
                unsafe {
                    self.webview.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                        &NSString::from_str(&program.script()),
                        self.frame.as_deref(),
                        &self.world,
                        Some(&completion),
                    )
                };
                return;
            }
            EvaluationStage::Eval => (program.eval_body(), None),
            EvaluationStage::Expression => (program.expression_body(), None),
            EvaluationStage::Then => {
                let input = input
                    .map(|input| input.retain())
                    .unwrap_or_else(|| Retained::into_super(Retained::into_super(NSNull::null())));
                let arguments =
                    NSDictionary::from_retained_objects(&[&*NSString::from_str("input")], &[input]);
                (program.then_body().unwrap_or_default(), Some(arguments))
            }
        };
        unsafe {
            self.webview.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(&body),
                arguments.as_deref(),
                self.frame.as_deref(),
                &self.world,
                Some(&completion),
            )
        };
    }

    pub(super) fn complete(
        &self,
        stage: EvaluationStage,
        result: Option<&AnyObject>,
        error: Option<&NSError>,
    ) {
        if let Some(error) = error {
            // A page exception carries its own text; localizedDescription is generic.
            let exception = error
                .userInfo()
                .objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"))
                .and_then(|value| value.downcast::<NSString>().ok())
                .map(|value| value.to_string());
            if exception.is_none() {
                // WebKit-level failures differ across macOS releases; page text is never logged.
                eprintln!(
                    "WKWebView evaluation failed ({} {}): {}",
                    error.domain(),
                    error.code(),
                    error.localizedDescription()
                );
                if !matches!(stage, EvaluationStage::Script)
                    && protocol::async_result_lost(&error.domain().to_string(), error.code() as i64)
                {
                    return self.fail(evaluation::RESULT_LOST);
                }
            }
            let message = exception.unwrap_or_else(|| error.localizedDescription().to_string());
            if matches!(stage, EvaluationStage::Expression) && evaluation::compile_failed(&message)
            {
                return self.run(EvaluationStage::Script, None);
            }
            return self.fail(&message);
        }
        if matches!(stage, EvaluationStage::Script) {
            if self.then.is_some() {
                return self.run(EvaluationStage::Then, result);
            }
            return protocol::reply(self.id, Some(json!({ "value": script_value(result) })));
        }
        let text = result
            .and_then(|result| result.downcast_ref::<NSString>())
            .map(|text| text.to_string());
        if matches!(stage, EvaluationStage::Eval)
            && text.as_deref() == Some(evaluation::EVAL_BLOCKED)
        {
            return self.run(EvaluationStage::Expression, None);
        }
        let mut value = match text {
            Some(text) => serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
            None => serde_json::Value::Null,
        };
        if matches!(stage, EvaluationStage::Expression) {
            if let Some(thrown) = value.get("thrown").and_then(|thrown| thrown.as_str()) {
                return self.fail(thrown);
            }
            value = value.get_mut("value").map(serde_json::Value::take).unwrap_or_default();
        }
        protocol::reply(self.id, Some(json!({ "value": value })));
    }

    pub(super) fn fail(&self, message: &str) {
        protocol::failure(
            self.id,
            "evaluation-failed",
            message.chars().take(1024).collect::<String>(),
        );
    }
}

/// A script's completion value as JSON; values JSON can't hold (dates) become null.
pub(super) fn script_value(result: Option<&AnyObject>) -> serde_json::Value {
    let Some(result) = result else { return serde_json::Value::Null };
    unsafe {
        NSJSONSerialization::dataWithJSONObject_options_error(
            result,
            NSJSONWritingOptions::FragmentsAllowed,
        )
    }
    .ok()
    .and_then(|data| serde_json::from_slice(&data.to_vec()).ok())
    .unwrap_or(serde_json::Value::Null)
}
