//! The shared page commands as DevTools protocol calls, which is how WebView2 lets a host
//! reach into a page.
use serde_json::{json, Value};
use skiff::evaluation::{Evaluation, EVAL_BLOCKED, RESULT_LOST};
use skiff::protocol::{key_text, Input, KeyAction, MouseAction, Screenshot};

pub type Call = (&'static str, Value);

/// `Runtime.evaluate` of a program in one context, or the target's own page without one.
/// DevTools lets the evaluation through a page's content security policy.
pub fn evaluate(program: &Evaluation, context: Option<i64>) -> Call {
    let mut params = json!({
        "expression": format!("(async () => {{\n{}\n}})()", program.eval_body()),
        "awaitPromise": true, "returnByValue": true, "userGesture": true,
    });
    if let Some(context) = context {
        params["contextId"] = json!(context);
    }
    ("Runtime.evaluate", params)
}

/// The value an evaluation produced, or what it threw.
pub fn evaluated(result: Result<Value, String>) -> Result<Value, String> {
    // The only protocol errors here are the context or the document going away.
    let result = result.map_err(|_| RESULT_LOST.to_string())?;
    if let Some(details) = result.get("exceptionDetails") {
        let text = details["exception"]["description"]
            .as_str()
            .or_else(|| details["exception"]["value"].as_str())
            .or_else(|| details["text"].as_str())
            .unwrap_or("Evaluation failed.");
        // The lines after the first are a stack through the helper's own code.
        return Err(text.lines().next().unwrap_or_default().to_string());
    }
    match result["result"]["value"].as_str() {
        Some(EVAL_BLOCKED) => Err("The page does not allow evaluation.".into()),
        Some(text) => serde_json::from_str(text).map_err(|error| error.to_string()),
        None => Ok(Value::Null),
    }
}

/// The context a remote object lives in. Its id reads `<isolate>.<context>.<object>`.
pub fn object_context(object: &Value) -> Option<i64> {
    object["objectId"].as_str()?.split('.').nth(1)?.parse().ok()
}

/// The calls that deliver one input event. `pressed` is whether the button is down.
pub fn input(input: &Input, pressed: bool) -> Vec<Call> {
    let present = |mut value: Value| {
        if let Some(fields) = value.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        value
    };
    match input {
        Input::Mouse { action, x, y, click_count, delta_x, delta_y } => {
            let mut params = json!({ "x": x, "y": y });
            match action {
                MouseAction::Wheel => {
                    params["type"] = json!("mouseWheel");
                    params["deltaX"] = json!(delta_x.unwrap_or(0.0));
                    params["deltaY"] = json!(delta_y.unwrap_or(0.0));
                }
                MouseAction::Move => {
                    params["type"] = json!("mouseMoved");
                    if pressed {
                        params["button"] = json!("left");
                        params["buttons"] = json!(1);
                    }
                }
                MouseAction::Down | MouseAction::Up => {
                    let down = *action == MouseAction::Down;
                    params["type"] = json!(if down { "mousePressed" } else { "mouseReleased" });
                    params["button"] = json!("left");
                    params["buttons"] = json!(u8::from(down));
                    params["clickCount"] = json!(click_count.unwrap_or(0).clamp(0, 3));
                }
            }
            vec![("Input.dispatchMouseEvent", params)]
        }
        Input::Key { action, key, code, modifiers, text, unmodified_text, commands } => {
            const TYPING: u32 = 1 | 2 | 4; // Alt, Control and Meta make a key a shortcut.
            let typed = key.as_deref().and_then(|key| match key {
                "Enter" => Some("\r"),
                key if key.chars().count() == 1 => Some(key),
                _ => None,
            });
            let text = key_text(text).or(typed.filter(|_| modifiers.unwrap_or(0) & TYPING == 0));
            let key = key.as_deref().or(text);
            let code = code.clone().or_else(|| key.and_then(letter_code));
            let params = json!({
                "key": key, "code": code, "modifiers": modifiers,
                "windowsVirtualKeyCode": code.as_deref().and_then(virtual_key),
            });
            let mut calls = Vec::new();
            if matches!(action, KeyAction::Down | KeyAction::Char) {
                let mut down = params.clone();
                down["type"] = json!(if text.is_some() { "keyDown" } else { "rawKeyDown" });
                down["text"] = json!(text);
                down["unmodifiedText"] = json!(key_text(unmodified_text).or(text));
                down["commands"] = json!(commands);
                calls.push(("Input.dispatchKeyEvent", present(down)));
            }
            if matches!(action, KeyAction::Up | KeyAction::Char) {
                let mut up = params;
                up["type"] = json!("keyUp");
                calls.push(("Input.dispatchKeyEvent", present(up)));
            }
            calls
        }
        Input::Text { text } => vec![("Input.insertText", json!({ "text": text }))],
    }
}

/// The DOM `code` of a single typed letter or digit.
fn letter_code(key: &str) -> Option<String> {
    let mut chars = key.chars();
    let first = chars.next().filter(|_| chars.next().is_none())?;
    match first {
        'a'..='z' | 'A'..='Z' => Some(format!("Key{}", first.to_ascii_uppercase())),
        '0'..='9' => Some(format!("Digit{first}")),
        _ => None,
    }
}

/// The Windows virtual key code of a DOM `code`.
fn virtual_key(code: &str) -> Option<u32> {
    let single = |rest: &str| {
        rest.bytes().next().filter(|byte| rest.len() == 1 && byte.is_ascii_alphanumeric())
    };
    if let Some(byte) =
        code.strip_prefix("Key").or_else(|| code.strip_prefix("Digit")).and_then(single)
    {
        return Some(u32::from(byte));
    }
    if let Some(number @ 1..=24) = code.strip_prefix('F').and_then(|rest| rest.parse::<u32>().ok())
    {
        return Some(0x6F + number);
    }
    Some(match code {
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Enter" => 0x0D,
        "Escape" => 0x1B,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "Insert" => 0x2D,
        "Delete" => 0x2E,
        "Semicolon" => 0xBA,
        "Equal" => 0xBB,
        "Comma" => 0xBC,
        "Minus" => 0xBD,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "Backquote" => 0xC0,
        "BracketLeft" => 0xDB,
        "Backslash" => 0xDC,
        "BracketRight" => 0xDD,
        "Quote" => 0xDE,
        _ => return None,
    })
}

/// A capture of a viewport rect, given where `Page.getLayoutMetrics` says the viewport is
/// in the page: clips count from the page's top left.
pub fn screenshot(shot: &Screenshot, metrics: &Value) -> Call {
    let page = |axis: &str| metrics["cssVisualViewport"][axis].as_f64().unwrap_or(0.0);
    let mut params = json!({
        "format": if shot.png { "png" } else { "jpeg" }, "captureBeyondViewport": false,
        "clip": {
            "x": shot.rect.x + page("pageX"), "y": shot.rect.y + page("pageY"),
            "width": shot.rect.width, "height": shot.rect.height, "scale": shot.scale,
        },
    });
    if !shot.png {
        params["quality"] = json!(shot.quality.round() as u32);
    }
    ("Page.captureScreenshot", params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skiff::protocol::Bounds;

    fn calls(json: Value, pressed: bool) -> Vec<Value> {
        input(&serde_json::from_value(json).unwrap(), pressed)
            .into_iter()
            .map(|(_, params)| params)
            .collect()
    }

    #[test]
    fn evaluations_report_values_exceptions_and_lost_documents() {
        let program = Evaluation { expression: "1 + 1", guard: None, then: None };
        let (method, params) = evaluate(&program, Some(7));
        assert_eq!((method, &params["contextId"]), ("Runtime.evaluate", &json!(7)));
        assert!(params["expression"].as_str().unwrap().contains("(0, eval)(\"1 + 1\")"));
        assert!(evaluate(&program, None).1.get("contextId").is_none());

        assert_eq!(
            evaluated(Ok(json!({ "result": { "type": "string", "value": "{\"a\":[1]}" } }))),
            Ok(json!({ "a": [1] }))
        );
        assert_eq!(
            evaluated(Ok(json!({ "result": { "type": "object", "value": null } }))),
            Ok(Value::Null)
        );
        let thrown = |exception: Value| {
            evaluated(Ok(json!({ "result": {}, "exceptionDetails": {
                "text": "Uncaught (in promise)", "exception": exception
            } })))
        };
        assert_eq!(
            thrown(json!({ "description": "Error: boom\n    at eval" })),
            Err("Error: boom".into())
        );
        assert_eq!(thrown(json!({ "value": "plain" })), Err("plain".into()));
        assert_eq!(thrown(json!({})), Err("Uncaught (in promise)".into()));
        assert_eq!(
            evaluated(Err("Cannot find context with specified id".into())),
            Err(RESULT_LOST.into())
        );
        assert!(evaluated(Ok(json!({ "result": { "value": EVAL_BLOCKED } }))).is_err());
    }

    #[test]
    fn objects_name_their_context() {
        assert_eq!(object_context(&json!({ "objectId": "-4418721232155279251.5.1" })), Some(5));
        for object in [json!({}), json!({ "objectId": "opaque" }), json!({ "objectId": "1.x.1" })] {
            assert_eq!(object_context(&object), None);
        }
    }

    #[test]
    fn mouse_events_carry_the_button_they_hold() {
        let event = |kind: &str| json!({ "kind": "mouse", "type": kind, "x": 1, "y": 2.5 });
        assert_eq!(
            calls(event("move"), false),
            [json!({ "type": "mouseMoved", "x": 1.0, "y": 2.5 })]
        );
        assert_eq!(calls(event("move"), true)[0]["buttons"], 1);
        assert_eq!(
            calls(
                json!({ "kind": "mouse", "type": "down", "x": 0, "y": 0, "clickCount": 2 }),
                false
            ),
            [json!({
                "type": "mousePressed", "x": 0.0, "y": 0.0, "button": "left", "buttons": 1,
                "clickCount": 2
            })]
        );
        assert_eq!(calls(event("up"), true)[0]["type"], "mouseReleased");
        assert_eq!(
            calls(json!({ "kind": "mouse", "type": "wheel", "x": 0, "y": 0, "deltaY": 40 }), false),
            [json!({ "type": "mouseWheel", "x": 0.0, "y": 0.0, "deltaX": 0.0, "deltaY": 40.0 })]
        );
    }

    #[test]
    fn keys_type_unless_a_modifier_makes_them_a_shortcut() {
        assert_eq!(
            calls(json!({ "kind": "key", "type": "down", "key": "a", "code": "KeyA" }), false),
            [json!({
                "type": "keyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 0x41,
                "text": "a", "unmodifiedText": "a"
            })]
        );
        let shortcut = calls(
            json!({
                "kind": "key", "type": "down", "key": "a", "code": "KeyA", "modifiers": 2,
                "commands": ["selectAll"]
            }),
            false,
        );
        assert_eq!(shortcut[0]["type"], "rawKeyDown");
        assert!(shortcut[0].get("text").is_none());
        assert_eq!(shortcut[0]["commands"], json!(["selectAll"]));
        let enter =
            calls(json!({ "kind": "key", "type": "char", "key": "Enter", "code": "Enter" }), false);
        assert_eq!(enter[0]["text"], "\r");
        assert_eq!(enter[0]["windowsVirtualKeyCode"], 0x0D);
        assert_eq!(enter[1]["type"], "keyUp");
        // A bare character finds its own key.
        let typed = calls(json!({ "kind": "key", "type": "char", "text": "7" }), false);
        assert_eq!((&typed[0]["key"], &typed[0]["code"]), (&json!("7"), &json!("Digit7")));
        assert_eq!(
            calls(
                json!({ "kind": "key", "type": "up", "key": "ArrowUp", "code": "ArrowUp" }),
                false
            ),
            [
                json!({ "type": "keyUp", "key": "ArrowUp", "code": "ArrowUp", "windowsVirtualKeyCode": 0x26 })
            ]
        );
        assert_eq!(virtual_key("F12"), Some(0x7B));
        assert_eq!(virtual_key("KeyAB"), None);
        assert_eq!(
            calls(json!({ "kind": "text", "text": "hi" }), false),
            [json!({ "text": "hi" })]
        );
    }

    #[test]
    fn screenshots_clip_the_scrolled_page() {
        let shot = Screenshot {
            rect: Bounds { x: 10.0, y: 20.0, width: 100.0, height: 50.0 },
            width: 100,
            height: 50,
            scale: 0.5,
            png: false,
            quality: 80.0,
        };
        let metrics = json!({ "cssVisualViewport": { "pageX": 0, "pageY": 1200 } });
        let (_, params) = screenshot(&shot, &metrics);
        assert_eq!(params["clip"]["y"], 1220.0);
        assert_eq!((&params["format"], &params["quality"]), (&json!("jpeg"), &json!(80)));
        let (_, params) = screenshot(&Screenshot { png: true, ..shot }, &Value::Null);
        assert_eq!(params["clip"]["y"], 20.0);
        assert!(params.get("quality").is_none());
    }
}
