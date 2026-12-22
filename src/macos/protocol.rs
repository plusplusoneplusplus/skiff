//! What only WebKit needs: key codes, evaluation bodies, its load errors and its limits.
use serde_json::Value;
pub use skiff::protocol::*;
#[cfg(target_os = "macos")]
pub use skiff::transport::output_failed;
use skiff::transport::MAX_ANNOTATION_PNG_BYTES;

/// Mac virtual key code (kVK_*) of a DOM `code`; unknown codes map to none.
pub fn mac_key_code(code: &str) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    const FUNCTION: [u16; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
    if let Some(letter) = code.strip_prefix("Key").filter(|rest| rest.len() == 1) {
        let byte = letter.as_bytes()[0];
        return byte.is_ascii_uppercase().then(|| LETTERS[(byte - b'A') as usize]);
    }
    if let Some(digit) = code.strip_prefix("Digit").and_then(|rest| rest.parse::<usize>().ok()) {
        return DIGITS.get(digit).copied();
    }
    if let Some(number) = code.strip_prefix('F').and_then(|rest| rest.parse::<usize>().ok()) {
        return number.checked_sub(1).and_then(|index| FUNCTION.get(index)).copied();
    }
    Some(match code {
        "Enter" => 36,
        "Tab" => 48,
        "Space" => 49,
        "Backspace" => 51,
        "Escape" => 53,
        "Delete" => 117,
        "Home" => 115,
        "End" => 119,
        "PageUp" => 116,
        "PageDown" => 121,
        "ArrowLeft" => 123,
        "ArrowRight" => 124,
        "ArrowDown" => 125,
        "ArrowUp" => 126,
        "Minus" => 27,
        "Equal" => 24,
        "BracketLeft" => 33,
        "BracketRight" => 30,
        "Backslash" => 42,
        "Semicolon" => 41,
        "Quote" => 39,
        "Comma" => 43,
        "Period" => 47,
        "Slash" => 44,
        "Backquote" => 50,
        _ => return None,
    })
}

/// The DOM `code` of a single typed letter or digit, for `char` input without a code.
pub fn letter_code(characters: &str) -> Option<String> {
    let mut chars = characters.chars();
    let first = chars.next().filter(|_| chars.next().is_none())?;
    if first.is_ascii_alphabetic() {
        Some(format!("Key{}", first.to_ascii_uppercase()))
    } else if first.is_ascii_digit() {
        Some(format!("Digit{first}"))
    } else {
        None
    }
}

/// AppKit `characters` for a key event: the typed text, or the control/function
/// character AppKit reports for a named key.
pub fn key_characters(key: &str, text: Option<&str>) -> String {
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        return text.to_string();
    }
    let function = |offset: u32| char::from_u32(0xF700 + offset).unwrap().to_string();
    match key {
        "Enter" => "\r".into(),
        "Tab" => "\t".into(),
        "Backspace" => "\u{7f}".into(),
        "Escape" => "\u{1b}".into(),
        " " => " ".into(),
        "ArrowUp" => function(0),
        "ArrowDown" => function(1),
        "ArrowLeft" => function(2),
        "ArrowRight" => function(3),
        "Delete" => function(0x28),
        "Home" => function(0x29),
        "End" => function(0x2B),
        "PageUp" => function(0x2C),
        "PageDown" => function(0x2D),
        _ => match key.strip_prefix('F').and_then(|rest| rest.parse::<u32>().ok()) {
            Some(number @ 1..=12) => function(3 + number),
            _ if key.chars().count() == 1 => key.to_string(),
            _ => String::new(),
        },
    }
}

/// Editing commands a key may perform (`commands`), as responder selectors.
pub fn editing_selector(command: &str) -> Option<String> {
    const ALLOWED: [&str; 8] =
        ["selectAll", "copy", "cut", "paste", "undo", "redo", "deleteBackward", "deleteForward"];
    ALLOWED.contains(&command).then(|| format!("{command}:"))
}

/// Ports the Fetch standard calls bad (Chromium refuses them with ERR_UNSAFE_PORT).
/// WebKit silently commits an empty document for its own blocked ports instead of
/// failing, so the helper refuses these main-frame loads itself.
const BAD_PORTS: &[u16] = &[
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697, 10080,
];

/// Page-world document-start script: geolocation requests fail with PERMISSION_DENIED,
/// asynchronously, as they do under the other engines' deny-all permission policy.
pub const GEOLOCATION_SCRIPT: &str = r#"(() => {
if (typeof Geolocation !== 'function') return;
const proto = typeof GeolocationPositionError === 'function' ? GeolocationPositionError.prototype : Object.prototype;
const denied = () => Object.create(proto, {
    code: { value: 1, enumerable: true }, message: { value: 'User denied Geolocation', enumerable: true },
});
const fail = error => { if (typeof error === 'function') setTimeout(() => error(denied()), 0); };
let watches = 0;
const method = value => ({ value, writable: true, configurable: true });
Object.defineProperties(Geolocation.prototype, {
    getCurrentPosition: method(function getCurrentPosition(success, error) { fail(error); }),
    watchPosition: method(function watchPosition(success, error) { fail(error); return ++watches; }),
    clearWatch: method(function clearWatch() {}),
});
})();"#;

pub const RESTRICTED_PORT_ERROR: &str = "Navigation failed: this address uses a restricted port.";

/// An HTTP(S) URL on a bad port; the scheme's default port is always allowed.
pub fn restricted_port(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.port().is_some_and(|port| BAD_PORTS.contains(&port))
    })
}

/// Height in points of the popup's "AI controlling" bar above its page; never taller
/// than the window content.
pub fn control_bar_height(content_height: f64, active: bool) -> f64 {
    if active {
        40.0_f64.min(content_height.max(0.0))
    } else {
        0.0
    }
}

/// Base64 PNG data as a `data:` URL when the decoded PNG fits the annotation limit.
pub fn annotation_data_url(base64: &str) -> Option<String> {
    let padding = base64.bytes().rev().take_while(|byte| *byte == b'=').count();
    let decoded = (base64.len() / 4 * 3).checked_sub(padding)?;
    (!base64.is_empty() && base64.len().is_multiple_of(4) && decoded <= MAX_ANNOTATION_PNG_BYTES)
        .then(|| format!("data:image/png;base64,{base64}"))
}

/// Names the site behind a page dialog; a port that is not the scheme's own is shown too.
pub fn dialog_title(host: &str, port: isize) -> String {
    match (host, port) {
        ("", _) => "This page says".into(),
        (host, 0 | 80 | 443) => format!("{host} says"),
        (host, port) => format!("{host}:{port} says"),
    }
}

/// macOS virtual key codes of the top-row digits 1–9 (kVK_ANSI_1…kVK_ANSI_9).
const DIGIT_KEY_CODES: [u16; 9] = [18, 19, 20, 21, 23, 22, 26, 28, 25];

/// The key of a chord: a top-row number key by its key code, so non-US layouts keep
/// Cmd+1–9, or the letter the layout types.
pub fn shortcut_key(key_code: u16, characters: &str) -> char {
    if let Some(index) = DIGIT_KEY_CODES.iter().position(|code| *code == key_code) {
        return char::from(b'1' + index as u8);
    }
    characters.chars().next().filter(char::is_ascii_alphabetic).unwrap_or('\0')
}

/// `window.open`/`target=_blank` requests with size, position or hidden toolbars are
/// popups (sign-in windows); anything else opens as a tab in main.
pub fn popup_window(has_size: bool, has_position: bool, toolbars: Option<bool>) -> bool {
    has_size || has_position || toolbars == Some(false)
}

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

/// Moves focus back to the main frame when no frame has it; a focused child frame
/// keeps it (its owner is the active element).
pub const RESTORE_FRAME_FOCUS: &str =
    "document.hasFocus() || !!document.activeElement?.matches('iframe,frame') || window.focus()";

/// Evaluation failure text when WebKit lost an async result because the document went
/// away (WebKit before macOS 26 reports that as an unsupported result type). It carries
/// the desktop's stale-context marker, so the desktop treats it as a destroyed context.
pub const RESULT_LOST: &str =
    "skiff-stale-context: the document changed before the result arrived.";

/// `WKErrorJavaScriptResultTypeIsUnsupported` or `WKErrorJavaScriptAsyncFunctionResultUnreachable`
/// from an async evaluation, whose body only returns JSON text or null.
pub fn async_result_lost(domain: &str, code: i64) -> bool {
    domain == "WKErrorDomain" && (code == 5 || code == 7)
}

/// Error text for a failed main-frame load, or None when the load was cancelled
/// (stop, a superseding navigation) or handed to a download, which are not page errors.
pub fn navigation_error(domain: &str, code: i64, description: &str) -> Option<String> {
    let cancelled = (domain == "NSURLErrorDomain" && code == -999)
        || (domain == "WebKitErrorDomain" && code == 102);
    (!cancelled).then(|| {
        let description = description.chars().take(512).collect::<String>();
        if description.is_empty() {
            format!("Navigation failed ({domain} {code})")
        } else {
            format!("Navigation failed: {description}")
        }
    })
}

/// A failed load rejected the server certificate (bad date, untrusted, unknown root,
/// not yet valid, client certificate rejected or required). A plain TLS failure
/// (-1200) is a connection error, as it is for Chromium.
pub fn certificate_error(domain: &str, code: i64) -> bool {
    domain == "NSURLErrorDomain" && (-1206..=-1201).contains(&code)
}

/// Main supplies the destination from its native Save dialog, never a page or renderer:
/// an absolute path of plain components.
pub fn allowed_download_destination(value: &str) -> bool {
    value.len() <= 1024
        && !value.chars().any(char::is_control)
        && value.strip_prefix('/').is_some_and(|tail| {
            tail.split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".." && part.len() <= 255)
        })
}

/// WebKit saves a response it cannot show, or one the server marks as an attachment.
pub fn download_response(can_show: bool, disposition: Option<&str>) -> bool {
    !can_show
        || disposition.is_some_and(|value| {
            value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("attachment")
        })
}

/// `--check` result for a macOS major version; WKWebView hosting requires macOS 14+.
pub fn availability(macos_major: Option<u64>) -> Value {
    match macos_major {
        Some(major) if major >= 14 => serde_json::json!({ "available": true }),
        _ => serde_json::json!({
            "available": false, "reason": "unsupported-platform",
            "message": "WKWebView requires macOS 14 or later."
        }),
    }
}

/// The parent window's number, from either field that carries one.
pub fn parent_window(command: &Command) -> Result<Option<isize>, &'static str> {
    let number = match (&command.parent, command.parent_window) {
        (Some(parent), _) => parent.parse::<i64>().ok(),
        (None, Some(number)) => Some(number),
        (None, None) => return Ok(None),
    };
    number
        .filter(|number| *number > 0)
        .and_then(|number| isize::try_from(number).ok())
        .map(Some)
        .ok_or("Invalid parent window.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_name_their_site() {
        assert_eq!(dialog_title("example.com", 0), "example.com says");
        assert_eq!(dialog_title("example.com", 443), "example.com says");
        assert_eq!(dialog_title("localhost", 5173), "localhost:5173 says");
        assert_eq!(dialog_title("", 0), "This page says");
    }

    #[test]
    fn restricted_ports_follow_the_fetch_bad_port_list() {
        assert!(restricted_port("http://127.0.0.1:1/failed"));
        assert!(restricted_port("https://example.com:6667/"));
        assert!(restricted_port("http://localhost:10080"));
        assert!(!restricted_port("http://127.0.0.1:2/"));
        assert!(!restricted_port("http://127.0.0.1:8080/"));
        // The scheme's own default port is never written out, even when spelled.
        assert!(!restricted_port("http://example.com:80/"));
        assert!(!restricted_port("https://example.com/"));
        assert!(!restricted_port("about:blank"));
        assert!(!restricted_port("ftp://example.com:21/"));
    }

    #[test]
    fn the_control_bar_never_outgrows_its_window() {
        assert_eq!(control_bar_height(600.0, true), 40.0);
        assert_eq!(control_bar_height(600.0, false), 0.0);
        assert_eq!(control_bar_height(25.0, true), 25.0);
        assert_eq!(control_bar_height(-1.0, true), 0.0);
    }

    #[test]
    fn chord_keys_are_top_row_digits_by_position_and_letters_by_layout() {
        for (index, code) in DIGIT_KEY_CODES.iter().enumerate() {
            assert_eq!(shortcut_key(*code, "&"), char::from(b'1' + index as u8));
        }
        assert_eq!(shortcut_key(13, "w"), 'w');
        // The keypad's 1 stays with the page.
        assert_eq!(shortcut_key(83, "1"), '\0');
        assert_eq!(shortcut_key(50, ""), '\0');
    }

    #[test]
    fn parent_windows_come_from_either_field() {
        let command = |parent: Option<&str>, parent_window| Command {
            parent: parent.map(str::to_string),
            parent_window,
            ..Command::default()
        };
        assert_eq!(parent_window(&command(None, None)), Ok(None));
        assert_eq!(parent_window(&command(Some("42"), None)), Ok(Some(42)));
        assert_eq!(parent_window(&command(None, Some(42))), Ok(Some(42)));
        for (parent, number) in [(Some("0"), None), (Some("window"), None), (None, Some(-1))] {
            assert!(parent_window(&command(parent, number)).is_err());
        }
    }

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
        assert!(async_result_lost("WKErrorDomain", 5) && async_result_lost("WKErrorDomain", 7));
        assert!(
            !async_result_lost("WKErrorDomain", 4) && !async_result_lost("NSURLErrorDomain", 5)
        );
        assert!(!compile_failed("TypeError: undefined is not an object"));
    }

    #[test]
    fn popup_windows_need_size_position_or_hidden_toolbars() {
        assert!(!popup_window(false, false, None));
        assert!(!popup_window(false, false, Some(true)));
        assert!(popup_window(true, false, None));
        assert!(popup_window(false, true, None));
        assert!(popup_window(false, false, Some(false)));
    }

    #[test]
    fn availability_requires_macos_14() {
        assert_eq!(availability(Some(14)), serde_json::json!({ "available": true }));
        assert_eq!(availability(Some(26))["available"], true);
        for version in [Some(13), Some(10), None] {
            let result = availability(version);
            assert_eq!(result["available"], false);
            assert_eq!(result["reason"], "unsupported-platform");
        }
    }

    #[test]
    fn cancelled_and_download_handoff_loads_are_not_page_errors() {
        assert_eq!(navigation_error("NSURLErrorDomain", -999, "cancelled"), None);
        assert_eq!(navigation_error("WebKitErrorDomain", 102, "interrupted"), None);
        assert_eq!(
            navigation_error("NSURLErrorDomain", -1004, "Could not connect to the server.")
                .unwrap(),
            "Navigation failed: Could not connect to the server."
        );
        assert_eq!(navigation_error("X", 7, "").unwrap(), "Navigation failed (X 7)");
    }

    #[test]
    fn only_server_certificate_failures_are_certificate_errors() {
        assert!(certificate_error("NSURLErrorDomain", -1202));
        assert!(certificate_error("NSURLErrorDomain", -1201));
        assert!(certificate_error("NSURLErrorDomain", -1206));
        assert!(!certificate_error("NSURLErrorDomain", -1200));
        assert!(!certificate_error("NSURLErrorDomain", -1004));
        assert!(!certificate_error("WebKitErrorDomain", -1202));
    }

    #[test]
    fn annotation_data_urls_are_byte_bounded_base64() {
        assert_eq!(annotation_data_url("iVBO").as_deref(), Some("data:image/png;base64,iVBO"));
        assert!(annotation_data_url("").is_none());
        assert!(annotation_data_url("iVB").is_none());
        let limit = MAX_ANNOTATION_PNG_BYTES / 3 * 4;
        assert!(annotation_data_url(&"A".repeat(limit)).is_some());
        // `limit` chars decode to MAX - 2 bytes; each padded tail adds one or two more.
        assert!(annotation_data_url(&format!("{}AAA=", "A".repeat(limit))).is_some());
        assert!(annotation_data_url(&format!("{}AAAA", "A".repeat(limit))).is_none());
    }

    #[test]
    fn keys_map_to_mac_key_codes_and_appkit_characters() {
        assert_eq!(mac_key_code("KeyA"), Some(0));
        assert_eq!(mac_key_code("KeyZ"), Some(6));
        assert_eq!(mac_key_code("Digit1"), Some(18));
        assert_eq!(mac_key_code("Digit0"), Some(29));
        assert_eq!(mac_key_code("F12"), Some(111));
        assert_eq!(mac_key_code("Enter"), Some(36));
        assert_eq!(mac_key_code("ArrowDown"), Some(125));
        assert_eq!(mac_key_code("Keya"), None);
        assert_eq!(mac_key_code("F13"), None);
        assert_eq!(mac_key_code("Unknown"), None);
        assert_eq!(key_characters("a", Some("A")), "A");
        assert_eq!(key_characters("Enter", None), "\r");
        assert_eq!(key_characters("Backspace", None), "\u{7f}");
        assert_eq!(key_characters("ArrowUp", None), "\u{f700}");
        assert_eq!(key_characters("Home", None), "\u{f729}");
        assert_eq!(key_characters("F1", None), "\u{f704}");
        assert_eq!(key_characters("Shift", None), "");
        assert_eq!(letter_code("q").as_deref(), Some("KeyQ"));
        assert_eq!(letter_code("7").as_deref(), Some("Digit7"));
        assert_eq!(letter_code("ab"), None);
        assert_eq!(editing_selector("selectAll").as_deref(), Some("selectAll:"));
        assert_eq!(editing_selector("terminate"), None);
    }

    #[test]
    fn download_destinations_are_plain_absolute_paths() {
        for path in ["/Users/me/Downloads/file.zip", "/tmp/a b/file", "/f"] {
            assert!(allowed_download_destination(path), "{path}");
        }
        let long = format!("/{}", "a".repeat(256));
        for path in [
            "",
            "/",
            "relative/file",
            "~/file",
            "/a/../file",
            "/a/./file",
            "/a//file",
            "/a/file/",
            "/a/\0file",
            "/a/\nfile",
            long.as_str(),
        ] {
            assert!(!allowed_download_destination(path), "{path:?}");
        }
        assert!(!allowed_download_destination(&format!("/{}", "a/".repeat(600))));
    }

    #[test]
    fn responses_download_when_unshowable_or_attachments() {
        assert!(download_response(false, None));
        assert!(download_response(true, Some("attachment")));
        assert!(download_response(true, Some(" Attachment ; filename=\"a.txt\"")));
        assert!(!download_response(true, Some("inline; filename=a.txt")));
        assert!(!download_response(true, Some("attachments")));
        assert!(!download_response(true, None));
    }
}
