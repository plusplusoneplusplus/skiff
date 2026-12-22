//! What main does to a page: scripts, input, captures and the frame tree. The commands
//! and replies are the shared ones; WebView2 carries them out over DevTools.
use super::*;
use calls::spawn;
use serde_json::Value;
use skiff::{
    evaluation::{Evaluation, RESULT_LOST},
    frames::{self, FrameMessage, FrameTracker, FRAME_HANDLER, FRAME_WORLD, MAIN_FRAME},
    protocol::{Input, MouseAction, Screenshot},
};
use std::collections::HashSet;

/// Isolated world for `evaluate` without a `world`.
const HELPER_WORLD: &str = "skiff";

/// Where a document runs: its DevTools session, none for the page's own, and the context
/// of the frame world in it.
#[derive(Clone, PartialEq)]
struct Document {
    session: Option<String>,
    context: i64,
}

/// Follows the page's frames from the first `frames` command until one switches it off.
/// It needs the DevTools runtime domain, which pages can notice, so it is not always on.
pub struct Frames {
    tracker: FrameTracker<Document>,
    /// Sessions of the frames that run in a process of their own.
    sessions: HashSet<String>,
    receivers: Vec<(ICoreWebView2DevToolsProtocolEventReceiver, i64)>,
}

const FRAME_EVENTS: [&str; 3] =
    ["Runtime.bindingCalled", "Target.attachedToTarget", "Target.detachedFromTarget"];

/// A reply that comes later is `None`.
pub type Outcome = std::result::Result<Option<Value>, &'static str>;

impl View {
    /// Handles the page commands; `None` for any other.
    pub fn page_command(self: &Rc<Self>, command: &Command) -> Option<Outcome> {
        Some(match command.op.as_str() {
            "evaluate" => self.evaluate(command),
            "frames" => self.list_frames(command),
            "input" => self.input(command),
            "screenshot" => self.screenshot(command),
            "focus-emulation" => match command.enabled {
                Some(enabled) => {
                    self.answer_when_done(
                        command.id,
                        vec![("Emulation.setFocusEmulationEnabled", json!({ "enabled": enabled }))],
                    );
                    Ok(None)
                }
                None => Err("Focus emulation state is required."),
            },
            "pixel-ratio" => Ok(Some(json!({ "value": self.pixel_ratio() }))),
            "site-info" => {
                self.site_info(command);
                Ok(None)
            }
            "view-state" => self.view_state().map(Some),
            _ => return None,
        })
    }

    /// Sends calls in order and answers the command once all are through.
    fn answer_when_done(self: &Rc<Self>, id: u64, calls: Vec<devtools::Call>) {
        let calls: Vec<_> = calls.into_iter().map(|call| self.devtools(None, call)).collect();
        spawn(async move {
            for call in calls {
                if let Err(message) = call.await {
                    return protocol::failure(id, "invalid", message);
                }
            }
            protocol::success(id);
        });
    }

    fn evaluate(self: &Rc<Self>, command: &Command) -> Outcome {
        let expression = command.expression.clone().ok_or("An expression is required.")?;
        let world = command.world.clone().unwrap_or_else(|| HELPER_WORLD.into());
        if world != "page" && !protocol::allowed_world(&world) {
            return Err("Invalid content world.");
        }
        let frame = command.frame.clone().filter(|frame| frame != MAIN_FRAME);
        if let Some(frame) = &frame {
            let known = self.frames.borrow();
            if known.as_ref().and_then(|frames| frames.tracker.info(frame)).is_none() {
                return Err("No frame for given id found.");
            }
        }
        let (id, guard, then) = (command.id, command.guard.clone(), command.then.clone());
        let view = self.clone();
        spawn(async move {
            let program = Evaluation {
                expression: &expression,
                guard: guard.as_deref(),
                then: then.as_deref(),
            };
            let result = match view.context(frame.as_deref(), &world).await {
                Some((session, context)) => {
                    let call = devtools::evaluate(&program, context);
                    devtools::evaluated(view.devtools(session.as_deref(), call).await)
                }
                None => Err(RESULT_LOST.into()),
            };
            match result {
                Ok(value) => protocol::reply(id, Some(json!({ "value": value }))),
                Err(message) => protocol::failure(
                    id,
                    "evaluation-failed",
                    message.chars().take(1024).collect::<String>(),
                ),
            }
        });
        Ok(None)
    }

    /// The session and context of a world in a frame. A page's own world needs no context
    /// id where the frame is its session's top one.
    async fn context(
        &self,
        frame: Option<&str>,
        world: &str,
    ) -> Option<(Option<String>, Option<i64>)> {
        let Some(frame) = frame else {
            return self.top_context(None, world).await;
        };
        let (document, parent, owner) = {
            let frames = self.frames.borrow();
            let tracker = &frames.as_ref()?.tracker;
            let (parent, owner) = tracker.owner(frame)?;
            (tracker.info(frame)?, parent, owner)
        };
        let session = document.session.clone();
        if world == FRAME_WORLD {
            return Some((session, Some(document.context)));
        }
        if session != parent.session {
            return self.top_context(session, world).await;
        }
        // The frame's own element knows its DevTools id and its document.
        let element = self
            .devtools(
                session.as_deref(),
                (
                    "Runtime.evaluate",
                    json!({
                        "contextId": parent.context,
                        "expression": format!("globalThis[Symbol.for('skiff.frame')].owner({owner})"),
                    }),
                ),
            )
            .await
            .ok()?;
        let element = element["result"]["objectId"].as_str()?.to_string();
        let node = self
            .devtools(
                session.as_deref(),
                ("DOM.describeNode", json!({ "objectId": element, "pierce": true })),
            )
            .await
            .ok()?;
        let context = if world == "page" {
            let node = node["node"]["contentDocument"]["backendNodeId"].as_i64()?;
            let document = self
                .devtools(session.as_deref(), ("DOM.resolveNode", json!({ "backendNodeId": node })))
                .await
                .ok()?;
            devtools::object_context(&document["object"])?
        } else {
            let frame = node["node"]["frameId"].as_str()?;
            self.isolated_world(session.as_deref(), frame, world).await?
        };
        Some((session, Some(context)))
    }

    async fn top_context(
        &self,
        session: Option<String>,
        world: &str,
    ) -> Option<(Option<String>, Option<i64>)> {
        if world == "page" {
            return Some((session, None));
        }
        let tree =
            self.devtools(session.as_deref(), ("Page.getFrameTree", json!({}))).await.ok()?;
        let frame = tree["frameTree"]["frame"]["id"].as_str()?;
        let context = self.isolated_world(session.as_deref(), frame, world).await?;
        Some((session, Some(context)))
    }

    async fn isolated_world(&self, session: Option<&str>, frame: &str, world: &str) -> Option<i64> {
        let call = ("Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": world }));
        self.devtools(session, call).await.ok()?["executionContextId"].as_i64()
    }

    fn input(self: &Rc<Self>, command: &Command) -> Outcome {
        let input = command.input.as_ref().ok_or("Input is required.")?;
        input.check()?;
        let calls = devtools::input(input, self.mouse_pressed.get());
        if let Input::Mouse { action: action @ (MouseAction::Down | MouseAction::Up), .. } = input {
            self.mouse_pressed.set(*action == MouseAction::Down);
        }
        self.answer_when_done(command.id, calls);
        Ok(None)
    }

    /// Device pixels per CSS pixel.
    fn pixel_ratio(&self) -> f64 {
        let mut scale = 0.0;
        let raster = self
            .controller
            .cast::<ICoreWebView2Controller3>()
            .and_then(|controller| unsafe { controller.RasterizationScale(&mut scale) });
        if raster.is_err() || scale <= 0.0 {
            scale = (unsafe { GetDpiForWindow(self.window) } as f64 / 96.0).max(1.0);
        }
        scale * self.page_zoom_percent.get() / 100.0
    }

    fn screenshot(self: &Rc<Self>, command: &Command) -> Outcome {
        let shot = Screenshot::new(command, self.pixel_ratio())?;
        let (view, id) = (self.clone(), command.id);
        spawn(async move {
            let metrics =
                view.devtools(None, ("Page.getLayoutMetrics", json!({}))).await.unwrap_or_default();
            let image = view.devtools(None, devtools::screenshot(&shot, &metrics)).await;
            match image.ok().as_ref().and_then(|image| image["data"].as_str()) {
                Some(data) => protocol::emit_capture(
                    json!({ "id": id, "ok": true, "result": { "data": data } }),
                ),
                None => protocol::failure(id, "capture-failed", "Browser screenshot failed."),
            }
        });
        Ok(None)
    }

    /// The certificate of the page's own site, and whether the last load failed on one.
    fn site_info(self: &Rc<Self>, command: &Command) {
        let failed = self.error.borrow().is_some();
        let mut facts = json!({ "certificateError": failed && self.certificate_error.get() });
        let id = command.id;
        let site = |value: &str| url::Url::parse(value).ok().filter(|url| url.scheme() == "https");
        let current = self.source().ok().as_deref().and_then(site);
        let wanted = command.url.as_deref().and_then(site);
        let same = current
            .zip(wanted)
            .filter(|(current, wanted)| !failed && current.host_str() == wanted.host_str());
        let Some((current, _)) = same else {
            return protocol::reply(id, Some(facts));
        };
        let origin = current.origin().ascii_serialization();
        let chain = self.devtools(None, ("Network.getCertificate", json!({ "origin": origin })));
        spawn(async move {
            let leaf = chain
                .await
                .ok()
                .and_then(|chain| protocol::base64_decode(chain["tableNames"][0].as_str()?));
            if let Some(certificate) = leaf.and_then(|leaf| skiff::certificate::summary(&leaf)) {
                facts["certificate"] = certificate;
            }
            protocol::reply(id, Some(facts));
        });
    }

    fn view_state(&self) -> std::result::Result<Value, &'static str> {
        let page = self.snapshot().map_err(|_| "Browser view state is unavailable.")?;
        let shown = self.popup || self.bounds.get().is_some();
        Ok(json!({
            "mode": match (self.popup, shown, self.background.get()) {
                (true, _, _) => "popup",
                (_, true, _) => "shown",
                (_, _, true) => "background",
                _ => "hidden",
            },
            "visible": shown,
            "key": self.focused.get(),
            "controlBar": self.control_turn.borrow().is_some(),
            "page": page,
        }))
    }

    /// Lists the frames, following them from now on. `enabled: false` stops that.
    fn list_frames(self: &Rc<Self>, command: &Command) -> Outcome {
        let id = command.id;
        if command.enabled == Some(false) {
            self.stop_frames();
            return Ok(Some(json!({ "frames": [] })));
        }
        if let Some(frames) = self.frames.borrow().as_ref() {
            return Ok(Some(json!({ "frames": frames.tracker.snapshot() })));
        }
        let receivers = self.frame_receivers().map_err(|error| {
            eprintln!("WebView2 frame events are unavailable: {error}");
            "This WebView2 Runtime cannot report frames."
        })?;
        *self.frames.borrow_mut() =
            Some(Frames { tracker: FrameTracker::default(), sessions: HashSet::new(), receivers });
        let view = self.clone();
        spawn(async move {
            view.follow_frames(None).await;
            // Frames already in the page tell their parents about themselves in messages.
            let settle = "new Promise(done => setTimeout(done, 100))";
            let _ = view
                .devtools(
                    None,
                    ("Runtime.evaluate", json!({ "expression": settle, "awaitPromise": true })),
                )
                .await;
            let frames = view
                .frames
                .borrow()
                .as_ref()
                .map_or(Vec::new(), |frames| frames.tracker.snapshot());
            protocol::reply(id, Some(json!({ "frames": frames })));
        });
        Ok(None)
    }

    /// Puts the tracking script in every document of a session, now and later, and asks
    /// for the sessions of the frames below it.
    async fn follow_frames(&self, session: Option<&str>) {
        let calls = [
            ("Runtime.enable", json!({})),
            ("Page.enable", json!({})),
            (
                "Runtime.addBinding",
                json!({ "name": FRAME_HANDLER, "executionContextName": FRAME_WORLD }),
            ),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": frames::script(FRAME_HANDLER), "worldName": FRAME_WORLD,
                    "runImmediately": true,
                }),
            ),
            (
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
            ),
        ]
        .map(|call| self.devtools(session, call));
        for call in calls {
            if let Err(error) = call.await {
                eprintln!("WebView2 frame tracking failed: {error}");
            }
        }
    }

    fn frame_receivers(
        self: &Rc<Self>,
    ) -> Result<Vec<(ICoreWebView2DevToolsProtocolEventReceiver, i64)>> {
        self.webview.cast::<ICoreWebView2_11>()?;
        FRAME_EVENTS
            .into_iter()
            .map(|method| {
                let receiver = unsafe {
                    self.webview.GetDevToolsProtocolEventReceiver(&HSTRING::from(method))?
                };
                let weak = Rc::downgrade(self);
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                            return Ok(());
                        };
                        let (session, params) = devtools_event(&args)?;
                        if let Ok(params) = serde_json::from_str(&params) {
                            view.frame_event(method, session, &params);
                        }
                        Ok(())
                    }));
                let mut token = 0;
                unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)? };
                Ok((receiver, token))
            })
            .collect()
    }

    fn frame_event(self: &Rc<Self>, method: &str, session: Option<String>, params: &Value) {
        if self.closed.get() {
            return;
        }
        let events = {
            let mut frames = self.frames.borrow_mut();
            let Some(frames) = frames.as_mut() else { return };
            if session.as_ref().is_some_and(|session| !frames.sessions.contains(session)) {
                return;
            }
            match method {
                "Runtime.bindingCalled" if params["name"] == FRAME_HANDLER => {
                    let (Some(message), Some(context)) = (
                        params["payload"].as_str().and_then(frames::frame_message),
                        params["executionContextId"].as_i64(),
                    ) else {
                        return;
                    };
                    match message {
                        FrameMessage::Document { token, url, origin, name, main } => {
                            let main = main && session.is_none();
                            let document = Document { session, context };
                            frames.tracker.document(&token, document, &url, &origin, &name, main)
                        }
                        FrameMessage::Child { token, child, owner } => {
                            frames.tracker.link(&token, &child, owner)
                        }
                        FrameMessage::Gone { token } => frames.tracker.gone(&token),
                    }
                }
                "Target.attachedToTarget" if params["targetInfo"]["type"] == "iframe" => {
                    let Some(session) = params["sessionId"].as_str().map(str::to_string) else {
                        return;
                    };
                    if frames.sessions.len() < 256 && frames.sessions.insert(session.clone()) {
                        let view = self.clone();
                        spawn(async move { view.follow_frames(Some(&session)).await });
                    }
                    return;
                }
                "Target.detachedFromTarget" => {
                    let Some(session) = params["sessionId"].as_str() else { return };
                    frames.sessions.remove(session);
                    frames
                        .tracker
                        .gone_where(|document| document.session.as_deref() == Some(session))
                }
                _ => return,
            }
        };
        for event in events {
            protocol::emit(event.to_json(&self.id));
        }
    }

    /// Stops following frames and takes the tracking back out of the page.
    pub fn stop_frames(&self) {
        let Some(frames) = self.frames.borrow_mut().take() else { return };
        for (receiver, token) in frames.receivers {
            if let Err(error) = unsafe { receiver.remove_DevToolsProtocolEventReceived(token) } {
                eprintln!("WebView2 frame event cleanup failed: {error}");
            }
        }
        if self.closed.get() || self.error.borrow().is_some() {
            return;
        }
        // Detaching ends every frame session, and with it what was set up there.
        for call in [
            (
                "Target.setAutoAttach",
                json!({ "autoAttach": false, "waitForDebuggerOnStart": false, "flatten": true }),
            ),
            ("Runtime.removeBinding", json!({ "name": FRAME_HANDLER })),
            ("Page.disable", json!({})),
            ("Runtime.disable", json!({})),
        ] {
            drop(self.devtools(None, call));
        }
    }
}
