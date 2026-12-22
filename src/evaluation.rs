//! The JavaScript an `evaluate` request turns into.

/// One `evaluate` request: `guard` runs first in the same call (a document check),
/// `then` is a function expression applied to the expression's awaited value.
#[derive(Clone, Copy)]
pub struct Evaluation<'a> {
    pub expression: &'a str,
    pub guard: Option<&'a str>,
    pub then: Option<&'a str>,
}

impl Evaluation<'_> {
    fn guard(&self) -> String {
        self.guard.map(|guard| format!("{guard}\n")).unwrap_or_default()
    }

    fn then(&self) -> String {
        self.then.map(|then| format!("value = await ({then})(value);\n")).unwrap_or_default()
    }

    /// Runs the expression through `eval`, as CDP does, so its awaited result comes back
    /// as JSON text (null when JSON has no text for it, as for `undefined` and functions),
    /// independent of WebKit's object bridging. WebKit before macOS 26 fails an `undefined`
    /// result as an unsupported type, so the body never returns one.
    pub fn eval_body(&self) -> String {
        format!(
            "{}try {{ (0, eval)('0'); }} catch (error) {{ if (error instanceof EvalError) return {}; throw error; }}\n\
             let value = await (0, eval)({});\n{}return JSON.stringify(value) ?? null;",
            self.guard(),
            serde_json::to_string(EVAL_BLOCKED).unwrap_or_default(),
            serde_json::to_string(self.expression).unwrap_or_default(),
            self.then(),
        )
    }

    /// The CSP-proof form of `eval_body`: WebKit compiles the function body itself, so no
    /// string is evaluated. A page exception comes back in-band as `{thrown}`, so an error
    /// reply means the body did not compile (a statement list), and nothing ran.
    pub fn expression_body(&self) -> String {
        format!(
            "let value;\ntry {{ {}value = await (\n{}\n);\n{}}} catch (error) {{ return JSON.stringify({{ thrown: String(error) }}); }}\n\
             return JSON.stringify({{ value: value === undefined ? null : value }});",
            self.guard(),
            self.expression,
            self.then(),
        )
    }

    /// A statement list for `evaluateJavaScript`, which returns its completion value.
    pub fn script(&self) -> String {
        format!("{}{}", self.guard(), self.expression)
    }

    /// Applies `then` to a script's completion value, passed in as `input`.
    pub fn then_body(&self) -> Option<String> {
        self.then.map(|then| {
            format!("const value = await ({then})(input);\nreturn JSON.stringify(value) ?? null;")
        })
    }
}

/// What `eval_body` returns, before running anything, when the page's CSP or Trusted
/// Types refuse `eval` (page world only; isolated worlds allow it). Never valid JSON.
pub const EVAL_BLOCKED: &str = "\u{0}skiff:eval-blocked";

/// An `expression_body` that failed to compile is retried as a plain script, whose
/// completion value WebKit returns (promises are not awaited there).
pub fn compile_failed(message: &str) -> bool {
    message.contains("SyntaxError")
}

/// Evaluation failure text when the document went away before the result arrived. It carries
/// the desktop's stale-context marker, so the desktop treats it as a destroyed context.
pub const RESULT_LOST: &str =
    "skiff-stale-context: the document changed before the result arrived.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluation_bodies_quote_guard_and_post_process() {
        let plain = Evaluation { expression: "document.title + \"\\n\"", guard: None, then: None };
        let body = plain.eval_body();
        assert!(body.starts_with(
            "try { (0, eval)('0'); } catch (error) { if (error instanceof EvalError) return \"\\u0000skiff:eval-blocked\"; throw error; }\n"
        ));
        assert!(body
            .contains("let value = await (0, eval)(\"document.title + \\\"\\\\n\\\"\");\nreturn"));
        assert!(body.ends_with("return JSON.stringify(value) ?? null;"));
        assert!(serde_json::from_str::<serde_json::Value>(EVAL_BLOCKED).is_err());
        assert_eq!(plain.script(), plain.expression);
        assert!(plain.then_body().is_none());

        let full = Evaluation {
            expression: "1 // trailing comment",
            guard: Some("check();"),
            then: Some("v => v"),
        };
        assert!(full.eval_body().starts_with("check();\ntry {"));
        assert!(full.eval_body().contains("value = await (v => v)(value);\nreturn"));
        let body = full.expression_body();
        assert!(body.contains("try { check();\nvalue = await (\n1 // trailing comment\n);\nvalue = await (v => v)(value);\n}"));
        assert!(body.contains("return JSON.stringify({ thrown: String(error) });"));
        assert_eq!(full.script(), "check();\n1 // trailing comment");
        assert!(full.then_body().unwrap().starts_with("const value = await (v => v)(input);"));
        assert!(full.then_body().unwrap().ends_with("return JSON.stringify(value) ?? null;"));
        assert!(compile_failed("SyntaxError: Unexpected token ';'"));
        assert!(!compile_failed("TypeError: undefined is not an object"));
    }
}
