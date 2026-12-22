//! What only WebView2 needs: its DevTools protocol passthrough and its error codes.
use serde_json::Value;
pub use skiff::protocol::*;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use skiff::transport::output_failed;
pub use skiff::transport::{MAX_ANNOTATION_PNG_BYTES, MAX_FAVICON_BYTES};

/// `E_INVALIDARG`: the helper or WebView2 refused the argument and changed nothing.
pub fn rejected_argument(code: i32) -> bool {
    code == 0x8007_0057_u32 as i32
}

/// Whether a `COREWEBVIEW2_PROCESS_FAILED_KIND` ends the page: the browser process (0) or
/// its main-frame renderer (1) exited. WebView2 restarts the GPU, utility and frame
/// processes itself, and an unresponsive page (2) can still recover.
pub fn page_process_failed(kind: i32) -> bool {
    matches!(kind, 0 | 1)
}

pub const CDP_EVENTS: &[&str] = &[
    "Page.frameAttached",
    "Page.frameNavigated",
    "Page.frameDetached",
    "Page.navigatedWithinDocument",
    "Page.lifecycleEvent",
    "Page.frameStartedLoading",
    "Page.frameStoppedLoading",
    "Runtime.executionContextCreated",
    "Runtime.executionContextDestroyed",
    "Runtime.executionContextsCleared",
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
    "Target.targetCrashed",
    "Inspector.detached",
];

pub fn allowed_cdp_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 256
        && session
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

#[derive(Default)]
pub struct CdpSessions(std::collections::HashMap<String, Option<String>>);

impl CdpSessions {
    pub fn contains(&self, session: &str) -> bool {
        allowed_cdp_session(session) && self.0.contains_key(session)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn event(
        &mut self,
        view: &str,
        method: &str,
        json: &str,
        session: Option<&str>,
    ) -> std::result::Result<Option<Value>, &'static str> {
        if !CDP_EVENTS.contains(&method) || session.is_some_and(|id| !self.contains(id)) {
            return Ok(None);
        }
        if json.len() > 900_000 {
            return Err("WebView2 CDP event exceeds the transport limit.");
        }
        let params: serde_json::Map<String, Value> = serde_json::from_str(json)
            .map_err(|_| "WebView2 CDP event params must be a JSON object.")?;
        if method == "Target.attachedToTarget" {
            let Some(id) = params
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| allowed_cdp_session(id))
            else {
                return Err("WebView2 returned an invalid CDP session.");
            };
            if params
                .get("targetInfo")
                .and_then(|target| target.get("type"))
                .and_then(Value::as_str)
                != Some("iframe")
            {
                return Ok(None);
            }
            if session == Some(id) || self.0.contains_key(id) {
                return Ok(None);
            }
            if self.0.len() >= 256 && !self.0.contains_key(id) {
                return Err("WebView2 CDP session limit exceeded.");
            }
            self.0.insert(id.to_string(), session.map(str::to_string));
        } else if method == "Target.detachedFromTarget" {
            if let Some(id) = params.get("sessionId").and_then(Value::as_str) {
                let mut removed = vec![id.to_string()];
                let mut index = 0;
                while index < removed.len() {
                    let parent = removed[index].clone();
                    removed.extend(
                        self.0
                            .iter()
                            .filter(|(_, owner)| owner.as_deref() == Some(&parent))
                            .map(|(id, _)| id.clone()),
                    );
                    index += 1;
                }
                for id in removed {
                    self.0.remove(&id);
                }
            }
        }
        let mut event = serde_json::json!({ "event": "cdp-event", "viewId": view, "method": method, "params": params });
        if let Some(session) = session {
            event["sessionId"] = Value::String(session.to_string());
        }
        if event.to_string().len() > 1_048_576 {
            return Err("WebView2 CDP event exceeds the framing limit.");
        }
        Ok(Some(event))
    }
}

pub fn cdp_arguments(command: &Command) -> Option<(&str, String)> {
    let method = command.method.as_deref()?;
    // A protocol method is Domain.command, not a script or a transport endpoint.
    let (domain, name) = method.split_once('.')?;
    if command.session_id.as_deref().is_some_and(|id| !allowed_cdp_session(id))
        || domain.is_empty()
        || name.is_empty()
        || method.len() > 256
        || !domain.bytes().chain(name.bytes()).all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return None;
    }
    Some((method, serde_json::to_string(&command.params.clone().unwrap_or_default()).ok()?))
}

pub fn cdp_response(id: u64, json: &str) -> std::result::Result<Value, serde_json::Error> {
    // Leave framing overhead below the desktop's 1 MiB per-message boundary.
    if json.len() > 900_000 {
        return Ok(serde_json::json!({
            "id": id, "ok": false, "reason": "invalid",
            "message": "WebView2 CDP result exceeds the transport limit; return a smaller result."
        }));
    }
    let result: Value = serde_json::from_str(json)?;
    Ok(serde_json::json!({ "id": id, "ok": true, "result": result }))
}

pub fn control_content_top(height: i32, dpi: i32, active: bool) -> i32 {
    if active {
        (40 * dpi.max(96) / 96).min(height.max(0))
    } else {
        0
    }
}

/// The engine's PNG rendering of the site icon as a bounded data URL. Anything
/// that is empty, oversized or not a PNG leaves the tab on its default icon.
pub fn favicon_data_url(png: &[u8]) -> Option<String> {
    png_data_url(png, MAX_FAVICON_BYTES)
}

pub fn annotation_data_url(png: &[u8]) -> Option<String> {
    png_data_url(png, MAX_ANNOTATION_PNG_BYTES)
}

fn png_data_url(png: &[u8], limit: usize) -> Option<String> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if png.len() > limit || !png.starts_with(&SIGNATURE) {
        return None;
    }
    let mut url = String::with_capacity(22 + png.len().div_ceil(3) * 4);
    url.push_str("data:image/png;base64,");
    for chunk in png.chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let triple = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        for index in 0..4 {
            url.push(if index <= chunk.len() {
                ALPHABET[(triple >> (18 - 6 * index) & 0x3f) as usize] as char
            } else {
                '='
            });
        }
    }
    Some(url)
}

/// Standard base64, as DevTools encodes binary values.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0);
    for symbol in text.trim_end_matches('=').bytes() {
        let value = match symbol {
            b'A'..=b'Z' => symbol - b'A',
            b'a'..=b'z' => symbol - b'a' + 26,
            b'0'..=b'9' => symbol - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push((bits >> held) as u8);
        }
    }
    Some(bytes)
}

/// Documents a view may show: pages, and the blank one a new window starts with, which
/// WebView2 reports without an address.
pub fn allowed_document(url: &str) -> bool {
    url.is_empty() || allowed_url(url, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skiff::transport::MAX_TRANSPORT_BYTES;
    use std::io;

    #[test]
    fn only_lost_pages_and_native_failures_count_as_crashes() {
        assert!(rejected_argument(-2147024809));
        assert!(!rejected_argument(-2147467259)); // E_FAIL
        for kind in 0..9 {
            assert_eq!(page_process_failed(kind), kind < 2, "{kind}");
        }
    }

    #[test]
    fn popup_content_reserves_trusted_chrome_at_each_dpi_and_restores_the_full_viewport() {
        assert_eq!(control_content_top(560, 96, true), 40);
        assert_eq!(control_content_top(560, 192, true), 80);
        assert_eq!(control_content_top(20, 192, true), 20);
        assert_eq!(control_content_top(0, 192, true), 0);
        assert_eq!(control_content_top(560, 192, false), 0);
    }

    #[test]
    fn new_windows_may_start_blank() {
        for url in ["", "about:blank", "https://example.test/"] {
            assert!(allowed_document(url), "{url}");
        }
        assert!(!allowed_document("file:///tmp/page.html"));
    }

    #[test]
    fn favicons_are_bounded_png_data_urls() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        assert_eq!(favicon_data_url(&png).unwrap(), "data:image/png;base64,iVBORw0KGgo=");
        let mut padded = png.to_vec();
        padded.push(0xff);
        assert_eq!(favicon_data_url(&padded).unwrap(), "data:image/png;base64,iVBORw0KGgr/");
        padded.push(0x00);
        assert_eq!(favicon_data_url(&padded).unwrap(), "data:image/png;base64,iVBORw0KGgr/AA==");
        assert_eq!(base64_decode("iVBORw0KGgr/AA=="), Some(padded.clone()));
        assert_eq!(base64_decode("not base64"), None);
        assert_eq!(favicon_data_url(&[]), None);
        assert_eq!(favicon_data_url(b"<svg onload=alert(1)>"), None);
        let mut large = png.to_vec();
        large.resize(MAX_FAVICON_BYTES, 0);
        assert!(favicon_data_url(&large).is_some());
        large.push(0);
        assert_eq!(favicon_data_url(&large), None);
    }

    #[test]
    fn annotations_have_an_independent_bounded_png_transport() {
        let command: Command =
            serde_json::from_str(r#"{"id":7,"op":"capture-annotation","viewId":"owned"}"#).unwrap();
        assert_eq!(command.op, "capture-annotation");
        assert_eq!(command.view_id.as_deref(), Some("owned"));
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.resize(MAX_FAVICON_BYTES + 1, 0);
        assert!(annotation_data_url(&png).is_some());
        assert!(favicon_data_url(&png).is_none());
        png.resize(MAX_ANNOTATION_PNG_BYTES, 0);
        assert!(annotation_data_url(&png).is_some());
        png.push(0);
        assert!(annotation_data_url(&png).is_none());
        assert!(annotation_data_url(b"not PNG").is_none());
        assert!(annotation_data_url(&[]).is_none());
    }

    fn command_line(expression: &str) -> String {
        serde_json::json!({
            "id": 7, "op": "cdp", "viewId": "owned", "method": "Runtime.evaluate",
            "params": { "expression": expression }
        })
        .to_string()
            + "\n"
    }

    #[test]
    fn native_transport_accepts_serializer_commands_above_32k_through_the_exact_1mib_boundary() {
        for expression in [
            "x".repeat(65_536),
            "\u{754c}".repeat(50_000),
            "x".repeat(MAX_TRANSPORT_BYTES - command_line("").len()),
        ] {
            let line = command_line(&expression);
            assert!(line.len() > 32_768 && line.len() <= MAX_TRANSPORT_BYTES);
            let mut input = io::BufReader::with_capacity(127, io::Cursor::new(line));
            let command = read_command(&mut input).unwrap().unwrap().unwrap();
            assert_eq!(command.id, 7);
            assert_eq!(command.params.unwrap()["expression"], expression);
            assert!(read_command(&mut input).unwrap().is_none());
        }
    }

    #[test]
    fn native_transport_bounds_and_drains_oversized_utf8_frames_before_the_next_command() {
        for expression in ["x".repeat(MAX_TRANSPORT_BYTES), "\u{754c}".repeat(400_000)] {
            let oversized = command_line(&expression);
            assert!(oversized.len() > MAX_TRANSPORT_BYTES);
            let mut input =
                io::BufReader::with_capacity(113, io::Cursor::new(oversized + &command_line("42")));
            assert_eq!(
                read_command(&mut input).unwrap().unwrap().unwrap_err().message,
                "Browser command exceeds the transport limit."
            );
            let command = read_command(&mut input).unwrap().unwrap().unwrap();
            assert_eq!(command.params.unwrap()["expression"], "42");
            assert!(read_command(&mut input).unwrap().is_none());
        }
    }

    #[test]
    fn native_transport_rejects_malformed_frames_without_echoing_data_and_accepts_final_eof_frame()
    {
        let mut input = io::Cursor::new(format!("invalid\n{}", command_line("42").trim_end()));
        assert_eq!(
            read_command(&mut input).unwrap().unwrap().unwrap_err().message,
            "Invalid browser command."
        );
        assert_eq!(read_command(&mut input).unwrap().unwrap().unwrap().id, 7);
        assert!(read_command(&mut input).unwrap().is_none());
        let mut input = io::Cursor::new(vec![0xff, b'\n']);
        assert!(read_command(&mut input).unwrap().unwrap().is_err());
    }

    #[test]
    fn frame_transport_accepts_typed_session_commands_and_only_minimal_event_names() {
        let command: Command = serde_json::from_str(
            r#"{"id":1,"op":"cdp","viewId":"owned","method":"Runtime.enable","sessionId":"child-session"}"#
        ).unwrap();
        assert_eq!(command.session_id.as_deref(), Some("child-session"));
        assert!(cdp_arguments(&command).is_some());
        let subscription: Command = serde_json::from_str(
            r#"{"id":2,"op":"cdp-subscribe","viewId":"owned","method":"Page.frameAttached","enabled":false}"#
        ).unwrap();
        assert_eq!(subscription.enabled, Some(false));
        assert!(CDP_EVENTS.contains(&subscription.method.as_deref().unwrap()));
        assert!(!CDP_EVENTS.contains(&"Network.requestWillBeSent"));
        for session in ["", "line\nbreak", "space invalid"] {
            let command: Command = serde_json::from_value(serde_json::json!({
                "id":3, "op":"cdp", "method":"Runtime.enable", "sessionId":session
            }))
            .unwrap();
            assert!(cdp_arguments(&command).is_none());
        }
        assert!(!allowed_cdp_session(&"x".repeat(257)));
        assert!(serde_json::from_str::<Command>(
            r#"{"id":1,"op":"cdp-subscribe","enabled":"true"}"#
        )
        .is_err());
    }

    fn attach(sessions: &mut CdpSessions, id: &str, parent: Option<&str>) -> Option<Value> {
        sessions
            .event(
                "owned",
                "Target.attachedToTarget",
                &serde_json::json!({
                    "sessionId": id, "targetInfo": { "type": "iframe" }
                })
                .to_string(),
                parent,
            )
            .unwrap()
    }

    #[test]
    fn frame_events_preserve_owned_root_and_nested_sessions_and_expire_descendants() {
        let mut sessions = CdpSessions::default();
        assert!(sessions
            .event("owned", "Runtime.executionContextsCleared", "{}", Some("foreign"))
            .unwrap()
            .is_none());
        assert!(attach(&mut sessions, "child", None).is_some());
        assert!(attach(&mut sessions, "nested", Some("child")).is_some());
        let event = sessions
            .event(
                "owned",
                "Runtime.executionContextCreated",
                r#"{"context":{"id":42}}"#,
                Some("nested"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(event["viewId"], "owned");
        assert_eq!(event["sessionId"], "nested");
        assert_eq!(event["params"]["context"]["id"], 42);
        let root = sessions.event("owned", "Page.frameAttached", "{}", None).unwrap().unwrap();
        assert!(root.get("sessionId").is_none());
        sessions
            .event("owned", "Target.detachedFromTarget", r#"{"sessionId":"child"}"#, None)
            .unwrap();
        assert!(!sessions.contains("child"));
        assert!(!sessions.contains("nested"));
        assert!(sessions
            .event("owned", "Runtime.executionContextsCleared", "{}", Some("nested"))
            .unwrap()
            .is_none());
        assert!(attach(&mut sessions, "replacement", None).is_some());
        sessions.clear();
        assert!(!sessions.contains("replacement"));
    }

    #[test]
    fn frame_sessions_cannot_be_worker_targets_duplicate_reparented_or_cyclic() {
        let mut sessions = CdpSessions::default();
        assert!(sessions
            .event(
                "owned",
                "Target.attachedToTarget",
                r#"{"sessionId":"worker","targetInfo":{"type":"worker"}}"#,
                None
            )
            .unwrap()
            .is_none());
        assert!(!sessions.contains("worker"));
        assert!(attach(&mut sessions, "child", None).is_some());
        assert!(attach(&mut sessions, "nested", Some("child")).is_some());
        assert!(attach(&mut sessions, "child", Some("nested")).is_none());
        assert!(attach(&mut sessions, "child", Some("child")).is_none());
        assert!(attach(&mut sessions, "foreign", Some("unknown")).is_none());
        sessions
            .event("owned", "Target.detachedFromTarget", r#"{"sessionId":"child"}"#, None)
            .unwrap();
        assert!(!sessions.contains("nested"));
    }

    #[test]
    fn frame_event_and_session_limits_fail_without_publishing_partial_payloads() {
        let mut sessions = CdpSessions::default();
        for i in 0..256 {
            attach(&mut sessions, &format!("s{i}"), None);
        }
        assert!(sessions
            .event(
                "owned",
                "Target.attachedToTarget",
                r#"{"sessionId":"overflow","targetInfo":{"type":"iframe"}}"#,
                None
            )
            .is_err());
        assert!(!sessions.contains("overflow"));
        for params in [
            "[]".to_string(),
            "invalid".to_string(),
            serde_json::json!({"value":"\u{754c}".repeat(300_001)}).to_string(),
        ] {
            assert!(sessions.event("owned", "Page.frameNavigated", &params, None).is_err());
        }
        assert!(sessions
            .event("owned", "Network.requestWillBeSent", "{}", None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn cdp_validates_methods_and_preserves_json_results_and_request_ids() {
        let command: Command = serde_json::from_str(
            r#"{"id":42,"op":"cdp","viewId":"7:tab:1","method":"Runtime.evaluate","params":{"expression":"'quoted\\value'","returnByValue":true}}"#,
        ).unwrap();
        let (method, params) = cdp_arguments(&command).unwrap();
        assert_eq!(method, "Runtime.evaluate");
        assert_eq!(
            serde_json::from_str::<Value>(&params).unwrap(),
            serde_json::json!(command.params)
        );
        for method in
            ["", "Runtime", ".evaluate", "Runtime.", "Runtime.evaluate()", "A.B.C", "A.\nB"]
        {
            let command: Command =
                serde_json::from_value(serde_json::json!({"id":1,"op":"cdp","method":method}))
                    .unwrap();
            assert!(cdp_arguments(&command).is_none());
        }
        assert!(serde_json::from_str::<Command>(
            r#"{"id":1,"op":"cdp","method":"Runtime.evaluate","params":[]}"#
        )
        .is_err());
        assert_eq!(
            cdp_response(42, r#"{"result":{"value":42}}"#).unwrap(),
            serde_json::json!({"id":42,"ok":true,"result":{"result":{"value":42}}})
        );
        assert!(cdp_response(42, "malformed").is_err());
    }

    #[test]
    fn oversized_cdp_results_return_small_correlated_errors() {
        let large = serde_json::json!({ "result": { "value": "x".repeat(1_100_000) } }).to_string();
        let response = cdp_response(42, &large).unwrap();
        assert_eq!(response["id"], 42);
        assert_eq!(response["ok"], false);
        assert_eq!(response["reason"], "invalid");
        assert!(response.to_string().len() < 256);
        assert_eq!(cdp_response(43, r#"{"result":{"value":42}}"#).unwrap()["ok"], true);
        let unicode = serde_json::json!({ "value": "\u{1f600}".repeat(250_000) }).to_string();
        assert_eq!(cdp_response(44, &unicode).unwrap()["ok"], false);
    }

    #[test]
    fn page_owned_history_titles_cannot_exceed_native_framing_limits() {
        let title = "\u{1f600}".repeat(300_000);
        let event =
            history_message("owned-view", "owned-view", "https://fixture.test/", &title, true)
                .unwrap();
        assert_eq!(event["title"].as_str().unwrap().chars().count(), 4096);
        assert!(event.to_string().len() < 20_000);
    }

    #[test]
    fn page_zoom_is_bounded_stepped_and_uses_a_typed_controller_command() {
        for percent in [50.0, 75.0, 100.0, 125.0, 150.0, 175.0, 200.0] {
            assert!(allowed_page_zoom(percent));
        }
        for percent in [f64::NAN, f64::INFINITY, 49.0, 201.0, 101.0] {
            assert!(!allowed_page_zoom(percent));
        }
        let command: Command = serde_json::from_str(
            r#"{"id":1,"op":"page-zoom","viewId":"7:tab:1","pageZoomPercent":125}"#,
        )
        .unwrap();
        assert_eq!(command.page_zoom_percent, Some(125.0));
        assert!(serde_json::from_str::<Command>(
            r#"{"id":1,"op":"page-zoom","pageZoomPercent":"125"}"#,
        )
        .is_err());
    }

    #[test]
    fn imports_cookie_attributes_independently_of_the_current_page() {
        let command: Command = serde_json::from_str(r#"{"id":1,"op":"import-cookies","viewId":"7:tab:1","cookies":[{"url":"https://app.example.com/","name":"session","value":"token","domain":".example.com","path":"/","secure":true,"httpOnly":true,"sameSite":"no_restriction","expirationDate":2000000000}]}"#).unwrap();
        let cookies = command.cookies.unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].url, "https://app.example.com/");
        assert_eq!(cookies[0].domain.as_deref(), Some(".example.com"));
        assert!(cookies[0].http_only);
        assert!(matches!(cookies[0].same_site, SameSite::None));
        assert_eq!(cookies[0].expiration_date, Some(2000000000.0));
        for invalid in [
            r#"{"id":1,"op":"import-cookies","cookies":[{"name":"a"}]}"#,
            r#"{"id":1,"op":"import-cookies","cookies":"a=b"}"#,
            r#"{"id":1,"op":"import-cookies","script":"unsafe"}"#,
        ] {
            assert!(serde_json::from_str::<Command>(invalid).is_err());
        }
    }
}
