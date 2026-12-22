//! The command interface every engine speaks, and the rules it enforces.
//!
//! A caller sends the same commands and gets the same replies and events whichever
//! engine hosts the page. What differs stays in the binary's platform modules: how an
//! engine is driven, and limits only one engine has.
pub use crate::cookies::{ImportCookie, SameSite};
use crate::transport::{
    write_line, Rejected, MAX_ANNOTATION_PIXELS, MAX_CAPTURE_REPLY_BYTES, MAX_TRANSPORT_BYTES,
};
use serde::Deserialize;
use serde_json::Value;
use std::io;

/// Raised when a change would break a caller written for the previous version. Additions
/// keep the number: callers ignore events and fields they do not know.
pub const VERSION: u32 = 1;

pub fn read_command(input: &mut impl io::BufRead) -> io::Result<Option<Result<Command, Rejected>>> {
    crate::transport::read_command(input)
}

/// The first event: the profile is open and commands are accepted.
pub fn ready(engine: &str) -> Value {
    serde_json::json!({ "event": "ready", "protocol": VERSION, "engine": engine })
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// A rectangle in device-independent pixels (top-left origin).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where a view sits, in device-independent pixels.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Where the parent window's content starts on the screen, in the units the system
    /// reports it: physical pixels on Windows, points on macOS. `x` and `y` count from it.
    /// Without it they count from the parent's own client area on Windows, and from the
    /// top left of the primary display on macOS.
    pub content_origin: Option<Point>,
}

/// Largest edge a view may have. Larger requests are rejected.
pub const MAX_VIEW_EDGE: f64 = 16_384.0;

impl ViewBounds {
    pub fn valid(&self) -> bool {
        let origin = self.content_origin.unwrap_or(Point { x: 0.0, y: 0.0 });
        (1.0..=MAX_VIEW_EDGE).contains(&self.width)
            && (1.0..=MAX_VIEW_EDGE).contains(&self.height)
            && [self.x, self.y, origin.x, origin.y].iter().all(|value| value.abs() <= 1.0e6)
    }

    /// The same rectangle counted from the screen's own origin.
    pub fn on_screen(&self) -> Bounds {
        let origin = self.content_origin.unwrap_or(Point { x: 0.0, y: 0.0 });
        Bounds {
            x: origin.x + self.x,
            y: origin.y + self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// One line from the caller. Every op takes the fields it needs and ignores the rest;
/// a field no op knows is rejected.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub id: u64,
    pub op: String,
    pub view_id: Option<String>,
    pub url: Option<String>,
    /// `open`/`parent`: the window the view belongs to, as a decimal handle: the `HWND` on
    /// Windows, the window number on macOS.
    pub parent: Option<String>,
    /// The macOS window number as a number, from before `parent` was shared.
    pub parent_window: Option<i64>,
    /// `open`/`bounds`: where the view goes; null hides it.
    pub bounds: Option<ViewBounds>,
    /// `open`/`parent`: whether the parent window is on show.
    pub visible: Option<bool>,
    /// `background`: keep a hidden page rendering while control runs. Also switches
    /// `focus-emulation` and `cdp-subscribe`.
    pub enabled: Option<bool>,
    /// `nav`: back, forward, reload or stop. `download-action`: what to do to a download.
    pub action: Option<String>,
    /// `open`/`page-zoom`: page zoom in percent, 50–200 in 25 steps.
    pub page_zoom_percent: Option<f64>,
    /// `open`/`tab-shortcuts`: report Cmd/Ctrl+1–9 and Cmd/Ctrl holds for tab switching.
    pub tab_shortcuts: Option<bool>,
    /// `evaluate`: JavaScript expression run in a content world (helper's own by default).
    pub expression: Option<String>,
    /// `evaluate`: `page` for the page's own world or a named isolated world.
    pub world: Option<String>,
    /// `evaluate`: frame id from `frame-navigated`; absent means the top-level frame.
    pub frame: Option<String>,
    /// `evaluate`: statements run first in the same call (main's document check).
    pub guard: Option<String>,
    /// `evaluate`: function expression applied to the expression's awaited value.
    pub then: Option<String>,
    /// `input`: one synthesized event for the web view.
    pub input: Option<Input>,
    /// `screenshot`: viewport rect in CSS pixels.
    pub rect: Option<Bounds>,
    /// `screenshot`: output size multiplier of the device pixel size, 0–1.
    pub scale: Option<f64>,
    /// `screenshot`: png or jpeg.
    pub format: Option<String>,
    /// `screenshot`: JPEG quality 0–100.
    pub quality: Option<f64>,
    /// `open`/`navigation-gate`: hold agent-driven cross-host navigations for site approval.
    pub navigation_gate: Option<bool>,
    /// `navigation-decision`: the held navigation main answers.
    pub gate_id: Option<u64>,
    /// `navigation-decision`: let the held navigation load or cancel it.
    pub allow: Option<bool>,
    /// `navigate`: the user approved this address, so the gate lets it and its origin through.
    pub approved: Option<bool>,
    /// `import-cookies`/`import-profile-cookies`: cookies added to the profile.
    pub cookies: Option<Vec<ImportCookie>>,
    /// `download-decide`/`download-action`: the helper's id for a held or running download.
    pub download_id: Option<String>,
    /// `download-decide` approve: absolute path from main's native Save dialog.
    pub destination: Option<String>,
    /// `control-activity`: the control turn driving a popup, or null when it ends.
    pub turn_id: Option<String>,
    /// `cdp`/`cdp-subscribe` (WebView2 only): a DevTools protocol method or event.
    pub method: Option<String>,
    pub params: Option<serde_json::Map<String, Value>>,
    /// `cdp` (WebView2 only): the frame session the method runs in.
    pub session_id: Option<String>,
    /// `open` (WebView2 only): report ClickOnce applications instead of downloading them.
    pub click_once_enabled: Option<bool>,
}

/// Most cookies one import may add.
pub const MAX_IMPORT_COOKIES: usize = 200;

/// The cookie domain to store: the given domain, else the URL's host (host-only).
/// Rejects batches main should never send so nothing is added from a bad batch.
pub fn import_cookie_domain(cookie: &ImportCookie) -> Option<String> {
    let url = url::Url::parse(&cookie.url).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || cookie.name.is_empty()
        || !cookie.path.starts_with('/')
        || cookie.expiration_date.is_some_and(|expiry| !expiry.is_finite())
    {
        return None;
    }
    let domain = cookie.domain.clone().or_else(|| url.host_str().map(str::to_string))?;
    (!domain.is_empty()).then_some(domain)
}

/// RFC 6265 domain and path matching for counting the cookies a URL would send.
/// `domain` uses NSHTTPCookie's form: a leading dot means the domain and its subdomains.
pub fn cookie_matches(url: &url::Url, domain: &str, path: &str, secure: bool) -> bool {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if secure && url.scheme() != "https" {
        return false;
    }
    let domain = domain.to_ascii_lowercase();
    let domain_match = match domain.strip_prefix('.') {
        Some(base) => host == base || host.ends_with(&format!(".{base}")),
        None => host == domain,
    };
    let request_path = url.path();
    let path_match = request_path == path
        || (request_path.starts_with(path)
            && (path.ends_with('/') || request_path[path.len()..].starts_with('/')));
    domain_match && path_match
}

/// Whether a cookie belongs to `site` or one of its subdomains, whatever its path.
/// `domain` uses NSHTTPCookie's form, with or without a leading dot.
pub fn cookie_of_site(site: &str, domain: &str) -> bool {
    let domain = domain.strip_prefix('.').unwrap_or(domain).to_ascii_lowercase();
    let site = site.to_ascii_lowercase();
    domain == site || domain.ends_with(&format!(".{site}"))
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum MouseAction {
    Move,
    Down,
    Up,
    Wheel,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum KeyAction {
    Down,
    Up,
    Char,
}

/// Synthesized input in CSS pixels of the viewport, mirroring the desktop's
/// `BrowserControlMouseInput`/`BrowserControlKeyInput`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Input {
    #[serde(rename_all = "camelCase")]
    Mouse {
        #[serde(rename = "type")]
        action: MouseAction,
        x: f64,
        y: f64,
        click_count: Option<i64>,
        delta_x: Option<f64>,
        delta_y: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Key {
        #[serde(rename = "type")]
        action: KeyAction,
        key: Option<String>,
        code: Option<String>,
        /// Bit mask: 1 Alt, 2 Control, 4 Meta, 8 Shift.
        modifiers: Option<u32>,
        text: Option<String>,
        unmodified_text: Option<String>,
        commands: Option<Vec<String>>,
    },
    Text {
        text: String,
    },
}

pub const MAX_INPUT_TEXT_CHARS: usize = 65_536;

impl Input {
    pub fn check(&self) -> Result<(), &'static str> {
        let fits =
            |text: &Option<String>| text.as_deref().is_none_or(|text| text.chars().count() <= 32);
        match self {
            Input::Mouse { x, y, .. } if !allowed_point(*x, *y) => Err("Invalid input point."),
            Input::Mouse { delta_x, delta_y, .. } => [delta_x, delta_y]
                .into_iter()
                .flatten()
                .all(|delta| delta.is_finite() && delta.abs() <= 1.0e5)
                .then_some(())
                .ok_or("Invalid wheel delta."),
            Input::Key { key, code, commands, .. } => {
                if !fits(key) || !fits(code) {
                    return Err("Invalid key.");
                }
                let mut commands = commands.iter().flatten();
                commands
                    .all(|command| EDITING_COMMANDS.contains(&command.as_str()))
                    .then_some(())
                    .ok_or("Unsupported editing command.")
            }
            Input::Text { text } => (text.chars().count() <= MAX_INPUT_TEXT_CHARS)
                .then_some(())
                .ok_or("Input text is too long."),
        }
    }
}

/// Editing commands a key may perform (`commands`), whatever keys the system binds to them.
/// Keys that edit by themselves, such as Backspace, need none.
pub const EDITING_COMMANDS: [&str; 6] = ["selectAll", "copy", "cut", "paste", "undo", "redo"];

/// Text a key event may type; anything longer goes through `text` input.
pub fn key_text(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.is_empty() && text.chars().count() <= 16)
}

pub fn allowed_point(x: f64, y: f64) -> bool {
    x.is_finite() && y.is_finite() && (-1.0e6..=1.0e6).contains(&x) && (-1.0e6..=1.0e6).contains(&y)
}

/// Named isolated worlds; `page` is reserved for the page's own world.
pub fn allowed_world(name: &str) -> bool {
    name != "page"
        && !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

/// A checked `screenshot` command.
#[derive(Debug, PartialEq)]
pub struct Screenshot {
    pub rect: Bounds,
    /// Output size in pixels.
    pub width: usize,
    pub height: usize,
    pub scale: f64,
    pub png: bool,
    /// JPEG quality, 0–100.
    pub quality: f64,
}

impl Screenshot {
    /// `device_scale` is the view's pixel ratio: output pixels per CSS pixel at scale 1.
    pub fn new(command: &Command, device_scale: f64) -> Result<Self, &'static str> {
        let rect = command.rect.ok_or("A screenshot area is required.")?;
        let png = match command.format.as_deref() {
            None | Some("png") => true,
            Some("jpeg") => false,
            Some(_) => return Err("Unsupported screenshot format."),
        };
        let quality = command.quality.unwrap_or(75.0);
        if !(0.0..=100.0).contains(&quality) {
            return Err("Invalid screenshot quality.");
        }
        let scale = command.scale.unwrap_or(1.0);
        let (width, height) = screenshot_pixels(&rect, device_scale, scale)
            .filter(|_| allowed_point(rect.x, rect.y))
            .ok_or("Invalid screenshot area.")?;
        Ok(Self { rect, width, height, scale, png, quality })
    }
}

/// Validated screenshot output size in pixels for a viewport rect.
pub fn screenshot_pixels(rect: &Bounds, device_scale: f64, scale: f64) -> Option<(usize, usize)> {
    let valid = |value: f64| value.is_finite() && value > 0.0;
    if !valid(rect.width)
        || !valid(rect.height)
        || !valid(device_scale)
        || !valid(scale)
        || scale > 1.0
    {
        return None;
    }
    let width = (rect.width * device_scale * scale).round().max(1.0);
    let height = (rect.height * device_scale * scale).round().max(1.0);
    let pixels = width * height;
    (width <= 16384.0 && height <= 16384.0 && pixels <= MAX_ANNOTATION_PIXELS as f64)
        .then_some((width as usize, height as usize))
}

/// Ids are the caller's own; a popup's is its root's with a suffix.
pub fn allowed_view_id(value: &str) -> bool {
    !value.is_empty()
        && value.encode_utf16().count() <= 1024
        && !value.chars().any(char::is_control)
}

/// Pages are HTTP(S) with a host; `about:blank` only where a caller may open one.
pub fn allowed_url(value: &str, allow_blank: bool) -> bool {
    if value == "about:blank" {
        return allow_blank;
    }
    value.len() <= 8192
        && !value.chars().any(char::is_control)
        && url::Url::parse(value)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

/// A turn id main can show and send back in `control-stop`.
pub fn allowed_control_turn(turn: Option<&str>) -> bool {
    turn.is_none_or(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
}

/// While a control turn drives the view, a new document on another host must wait for site
/// approval. Same-host loads stay on an already-shown site; back/forward and reload are not
/// new pages unless they redirect. Non-HTTP(S) targets are never asked about.
pub fn gate_navigation(current: &str, target: &str, new_document: bool) -> bool {
    if !new_document || !allowed_url(target, false) {
        return false;
    }
    let host = |value: &str| {
        url::Url::parse(value)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
    };
    host(current).is_none() || host(current) != host(target)
}

/// Exact origins approved for one view's active control lease, never shared across views.
#[derive(Default)]
pub struct NavigationApprovals(std::collections::HashSet<String>);

impl NavigationApprovals {
    fn origin(value: &str) -> Option<String> {
        url::Url::parse(value)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(|url| url.origin().ascii_serialization())
    }

    pub fn allow(&mut self, value: &str) -> Result<(), &'static str> {
        let origin = Self::origin(value).ok_or("Invalid navigation approval origin.")?;
        if self.0.len() >= 256 && !self.0.contains(&origin) {
            return Err("Navigation approval origin limit exceeded.");
        }
        self.0.insert(origin);
        Ok(())
    }

    pub fn contains(&self, value: &str) -> bool {
        Self::origin(value).is_some_and(|origin| self.0.contains(&origin))
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

pub fn annotation_preview_size_allowed(width: i64, height: i64) -> bool {
    width > 0
        && height > 0
        && width.checked_mul(height).is_some_and(|pixels| pixels <= MAX_ANNOTATION_PIXELS as i64)
}

pub fn allowed_page_zoom(percent: f64) -> bool {
    percent.is_finite() && (50.0..=200.0).contains(&percent) && (percent - 50.0) % 25.0 == 0.0
}

pub fn wire_title(title: &str) -> String {
    title.chars().take(4096).collect()
}

/// History is recorded by main from these; titles never create entries (`visit` false).
pub fn history_message(
    view_id: &str,
    source_view_id: &str,
    url: &str,
    title: &str,
    visit: bool,
) -> Option<Value> {
    allowed_url(url, false).then(|| {
        serde_json::json!({
            "event": if visit { "visited" } else { "title-updated" },
            "viewId": view_id, "sourceViewId": source_view_id, "url": url, "title": wire_title(title)
        })
    })
}

/// Browser chords the helper turns into requests for main instead of passing to the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Tab(u32),
    Close,
    OpenMenu,
    ReopenClosed,
    FocusAddress,
}

impl Shortcut {
    pub fn event(self) -> &'static str {
        match self {
            Shortcut::Tab(_) => "tab-shortcut-requested",
            Shortcut::Close => "close-requested",
            Shortcut::OpenMenu => "open-menu-requested",
            Shortcut::ReopenClosed => "reopen-closed-requested",
            Shortcut::FocusAddress => "focus-address-requested",
        }
    }

    pub fn message(self, view_id: &str) -> Value {
        let mut message = serde_json::json!({ "event": self.event(), "viewId": view_id });
        if let Shortcut::Tab(digit) = self {
            message["digit"] = digit.into();
        }
        message
    }
}

/// `primary` is the platform's shortcut key: Command on macOS, Ctrl on Windows. `other`
/// is any modifier that leaves the key with the page: Alt, Option, or Control on macOS.
#[derive(Debug, Clone, Copy, Default)]
pub struct Modifiers {
    pub primary: bool,
    pub shift: bool,
    pub other: bool,
}

/// Maps a key-down to a browser chord. `key` is the letter, or the digit of a top-row
/// number key whatever the layout prints on it.
pub fn shortcut(key: char, keys: Modifiers, tab_shortcuts: bool) -> Option<Shortcut> {
    if !keys.primary || keys.other {
        return None;
    }
    match (key.to_ascii_lowercase(), keys.shift) {
        (digit @ '1'..='9', false) if tab_shortcuts => digit.to_digit(10).map(Shortcut::Tab),
        ('w', _) => Some(Shortcut::Close),
        ('t', false) => Some(Shortcut::OpenMenu),
        ('t', true) => Some(Shortcut::ReopenClosed),
        ('l', false) => Some(Shortcut::FocusAddress),
        _ => None,
    }
}

/// The next report of the shortcut key being held for tab switching: `down` when a
/// modifier changed, or `None` when another key was pressed, which cancels a reported hold.
pub fn tab_modifier_report(down: Option<bool>, held: bool) -> Option<bool> {
    match down {
        Some(down) => (down != held).then_some(down),
        None => held.then_some(false),
    }
}

/// Serializes a message, enforcing the frame limit. Only a correlated capture reply may
/// use the larger capture budget. Any other oversized reply becomes a small correlated
/// `invalid` error, so the caller never has to discard an unbounded frame, and an
/// oversized event is left out.
pub fn encode(message: &Value, capture: bool) -> Option<String> {
    let encoded = message.to_string();
    let id = message.get("id").and_then(Value::as_u64);
    let limit = if capture && id.is_some_and(|id| id > 0) {
        MAX_CAPTURE_REPLY_BYTES
    } else {
        MAX_TRANSPORT_BYTES - 1
    };
    if encoded.len() <= limit {
        return Some(encoded);
    }
    id.map(|id| {
        serde_json::json!({ "id": id, "ok": false, "reason": "invalid", "message": OVERSIZED })
            .to_string()
    })
}

const OVERSIZED: &str = "The result exceeds the transport limit; return a smaller result.";

fn send(message: &Value, capture: bool) {
    match encode(message, capture) {
        Some(line) => write_line(&line),
        None => eprintln!("A {} event exceeds the transport limit.", message["event"]),
    }
}

pub fn emit(message: Value) {
    send(&message, false);
}

pub fn emit_capture(message: Value) {
    send(&message, true);
}

/// Correlated replies serialize `id` first; the desktop reads it from the frame prefix.
pub fn reply(id: u64, result: Option<Value>) {
    let mut line = format!("{{\"id\":{id},\"ok\":true");
    if let Some(result) = result {
        line.push_str(",\"result\":");
        line.push_str(&result.to_string());
    }
    line.push('}');
    if line.len() >= MAX_TRANSPORT_BYTES {
        failure(id, "invalid", OVERSIZED);
        return;
    }
    write_line(&line);
}

pub fn success(id: u64) {
    reply(id, None);
}

pub fn failure(id: u64, reason: &str, message: impl std::fmt::Display) {
    let message = serde_json::to_string(&message.to_string()).unwrap_or_else(|_| "\"\"".into());
    let reason = serde_json::to_string(reason).unwrap_or_else(|_| "\"invalid\"".into());
    write_line(&format!("{{\"id\":{id},\"ok\":false,\"reason\":{reason},\"message\":{message}}}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(input: &[u8]) -> Option<std::result::Result<Command, Rejected>> {
        read_command(&mut io::BufReader::with_capacity(64, input)).unwrap()
    }

    #[test]
    fn commands_are_strict_json_lines() {
        let command = read(
            br#"{"id":7,"op":"open","viewId":"view-1","url":"https://example.test/"}
"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!((command.id, command.op.as_str()), (7, "open"));
        assert_eq!(command.view_id.as_deref(), Some("view-1"));
        assert_eq!(
            read(b"{\"id\":1,\"op\":\"quit\",\"script\":\"x\"}\n").unwrap().unwrap_err().message,
            "Invalid browser command."
        );
        assert_eq!(read(b"{invalid\n").unwrap().unwrap_err().message, "Invalid browser command.");
        assert!(read(b"").is_none());
    }

    #[test]
    fn oversized_commands_are_rejected_and_the_stream_resyncs() {
        let mut input = format!(
            "{{\"id\":1,\"op\":\"open\",\"url\":\"{}\"}}\n",
            "x".repeat(MAX_TRANSPORT_BYTES)
        );
        input.push_str("{\"id\":2,\"op\":\"quit\"}\n");
        let mut reader = io::BufReader::with_capacity(4096, input.as_bytes());
        assert_eq!(
            read_command(&mut reader).unwrap().unwrap().unwrap_err().message,
            "Browser command exceeds the transport limit."
        );
        assert_eq!(read_command(&mut reader).unwrap().unwrap().unwrap().id, 2);
        assert!(read_command(&mut reader).unwrap().is_none());
    }

    #[test]
    fn view_bounds_count_from_the_parents_content() {
        let read = |bounds: &str| {
            serde_json::from_str::<Command>(&format!(
                r#"{{"id":1,"op":"bounds","bounds":{bounds}}}"#
            ))
            .map(|command| command.bounds)
        };
        let placed = read(
            r#"{"x":10.5,"y":111,"width":300,"height":200,"contentOrigin":{"x":-1200,"y":49}}"#,
        )
        .unwrap()
        .unwrap();
        assert!(placed.valid());
        assert_eq!(
            placed.on_screen(),
            Bounds { x: -1189.5, y: 160.0, width: 300.0, height: 200.0 }
        );
        let absolute = read(r#"{"x":1,"y":2,"width":300,"height":200}"#).unwrap().unwrap();
        assert_eq!(absolute.on_screen(), Bounds { x: 1.0, y: 2.0, width: 300.0, height: 200.0 });
        assert_eq!(read("null").unwrap(), None);
        for invalid in [
            ViewBounds { width: 0.0, ..absolute },
            ViewBounds { height: MAX_VIEW_EDGE + 1.0, ..absolute },
            ViewBounds { x: f64::NAN, ..absolute },
            ViewBounds { y: 2.0e6, ..absolute },
            ViewBounds { content_origin: Some(Point { x: f64::INFINITY, y: 0.0 }), ..absolute },
        ] {
            assert!(!invalid.valid(), "{invalid:?}");
        }
        for malformed in [
            r#"{"x":0,"y":0,"width":3}"#,
            r#""wide""#,
            r#"{"x":0,"y":0,"width":3,"height":3,"z":1}"#,
        ] {
            assert!(read(malformed).is_err(), "{malformed}");
        }
    }

    #[test]
    fn ready_names_the_protocol_and_engine() {
        assert_eq!(
            ready("webview2"),
            serde_json::json!({ "event": "ready", "protocol": 1, "engine": "webview2" })
        );
    }

    #[test]
    fn input_commands_parse_tagged_mouse_key_and_text_events() {
        let command = read(
            br#"{"id":1,"op":"input","viewId":"v","input":{"kind":"mouse","type":"down","x":10,"y":20.5,"clickCount":1}}
"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            command.input,
            Some(Input::Mouse {
                action: MouseAction::Down,
                x: 10.0,
                y: 20.5,
                click_count: Some(1),
                delta_x: None,
                delta_y: None
            })
        );
        let command = read(
            br#"{"id":2,"op":"input","viewId":"v","input":{"kind":"key","type":"down","key":"a","code":"KeyA","modifiers":4,"commands":["selectAll"]}}
"#,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            command.input,
            Some(Input::Key { action: KeyAction::Down, modifiers: Some(4), .. })
        ));
        let command = read(
            br#"{"id":3,"op":"input","viewId":"v","input":{"kind":"text","text":"hi"}}
"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(command.input, Some(Input::Text { text: "hi".into() }));
        let text = |chars: usize| Input::Text { text: "x".repeat(chars) };
        assert!(text(MAX_INPUT_TEXT_CHARS).check().is_ok());
        assert!(text(MAX_INPUT_TEXT_CHARS + 1).check().is_err());
        for (input, valid) in [
            (r#"{"kind":"mouse","type":"wheel","x":1,"y":1,"deltaY":-300}"#, true),
            (r#"{"kind":"mouse","type":"wheel","x":1,"y":1,"deltaY":1e6}"#, false),
            (r#"{"kind":"mouse","type":"move","x":1e7,"y":1}"#, false),
            (r#"{"kind":"key","type":"down","key":"a","commands":["selectAll"]}"#, true),
            (r#"{"kind":"key","type":"down","key":"a","commands":["terminate"]}"#, false),
        ] {
            let input: Input = serde_json::from_str(input).unwrap();
            assert_eq!(input.check().is_ok(), valid, "{input:?}");
        }
        for invalid in [
            &br#"{"id":4,"op":"input","input":{"kind":"mouse","type":"drag","x":1,"y":1}}
"#[..],
            &br#"{"id":5,"op":"input","input":{"kind":"touch"}}
"#[..],
        ] {
            assert!(read(invalid).unwrap().is_err());
        }
    }

    #[test]
    fn import_cookies_parse_and_validate() {
        let command = read(br#"{"id":1,"op":"import-profile-cookies","cookies":[{"url":"https://app.example.com/","name":"session","value":"token","domain":".example.com","path":"/","secure":true,"httpOnly":true,"sameSite":"no_restriction","expirationDate":2000000000}]}
"#).unwrap().unwrap();
        let cookies = command.cookies.unwrap();
        assert_eq!(cookies[0].same_site, SameSite::None);
        assert_eq!(import_cookie_domain(&cookies[0]).as_deref(), Some(".example.com"));
        for invalid in [
            r#"{"id":1,"op":"import-profile-cookies","cookies":[{"name":"a"}]}"#,
            r#"{"id":1,"op":"import-profile-cookies","cookies":"a=b"}"#,
            r#"{"id":1,"op":"import-profile-cookies","script":"unsafe"}"#,
        ] {
            assert!(read(format!("{invalid}\n").as_bytes()).unwrap().is_err(), "{invalid}");
        }
        let cookie = |url: &str, path: &str, domain: Option<&str>| ImportCookie {
            url: url.into(),
            name: "a".into(),
            value: "b".into(),
            domain: domain.map(str::to_string),
            path: path.into(),
            secure: false,
            http_only: false,
            same_site: SameSite::Lax,
            expiration_date: None,
        };
        assert_eq!(
            import_cookie_domain(&cookie("http://host.test:8080/x", "/", None)).as_deref(),
            Some("host.test")
        );
        assert!(import_cookie_domain(&cookie("file:///tmp/a", "/", None)).is_none());
        assert!(import_cookie_domain(&cookie("https://host.test/", "x", None)).is_none());
        assert!(import_cookie_domain(&cookie("https://host.test/", "/", Some(""))).is_none());
    }

    #[test]
    fn cookies_match_like_a_browser_sends_them() {
        let url = |value: &str| url::Url::parse(value).unwrap();
        let page = url("https://app.example.com/docs/page");
        assert!(cookie_matches(&page, ".example.com", "/", true));
        assert!(cookie_matches(&page, ".app.example.com", "/docs", false));
        assert!(cookie_matches(&page, "APP.example.com", "/docs/", false));
        assert!(!cookie_matches(&page, "example.com", "/", false), "host-only");
        assert!(!cookie_matches(&page, ".other.com", "/", false));
        assert!(!cookie_matches(&page, ".ample.com", "/", false));
        assert!(!cookie_matches(&page, ".example.com", "/doc", false), "partial segment");
        assert!(!cookie_matches(&page, ".example.com", "/admin", false));
        assert!(!cookie_matches(&url("http://app.example.com/"), ".example.com", "/", true));
        assert!(cookie_matches(&url("http://app.example.com/"), ".example.com", "/", false));
    }

    #[test]
    fn a_site_owns_its_own_and_its_subdomains_cookies() {
        for domain in ["example.com", ".example.com", "app.example.com", ".App.Example.com"] {
            assert!(cookie_of_site("example.com", domain), "{domain}");
        }
        for domain in ["com", ".com", "notexample.com", ".example.com.evil.test", ""] {
            assert!(!cookie_of_site("example.com", domain), "{domain}");
        }
    }

    #[test]
    fn control_activity_turns_are_bounded() {
        let command =
            read(b"{\"id\":1,\"op\":\"control-activity\",\"viewId\":\"7:tab:1:popup:1\",\"turnId\":\"turn\"}\n")
                .unwrap()
                .unwrap();
        assert_eq!(command.turn_id.as_deref(), Some("turn"));
        let command =
            read(b"{\"id\":2,\"op\":\"control-activity\",\"viewId\":\"7:tab:1:popup:1\",\"turnId\":null}\n")
                .unwrap()
                .unwrap();
        assert!(command.turn_id.is_none());
        assert!(allowed_control_turn(None));
        assert!(allowed_control_turn(Some("turn-1")));
        assert!(!allowed_control_turn(Some("")));
        assert!(!allowed_control_turn(Some("a\nb")));
        assert!(!allowed_control_turn(Some(&"x".repeat(513))));
    }

    #[test]
    fn view_ids_are_printable_and_bounded() {
        assert!(allowed_view_id("browser-view:1.a_b"));
        assert!(allowed_view_id(&format!("123:{}", "\u{754c}".repeat(512))));
        for id in ["", "bad\nid", &"x".repeat(1025)] {
            assert!(!allowed_view_id(id));
        }
    }

    #[test]
    fn navigation_policy_is_http_only() {
        for url in ["https://example.test/", "http://127.0.0.1:1234/"] {
            assert!(allowed_url(url, false));
        }
        for url in [
            "about:blank",
            "file:///tmp/page.html",
            "javascript:alert(1)",
            "skiff://x",
            "data:text/html,x",
            "example.test",
            "https://exa\nmple.test",
        ] {
            assert!(!allowed_url(url, false));
        }
        assert!(allowed_url("about:blank", true));
        assert!(!allowed_url("", true));
        assert!(!allowed_url(&format!("https://example.test/{}", "x".repeat(9000)), false));
    }

    #[test]
    fn page_zoom_takes_fixed_steps() {
        for percent in [50.0, 75.0, 100.0, 125.0, 200.0] {
            assert!(allowed_page_zoom(percent));
        }
        for percent in [f64::NAN, f64::INFINITY, 49.0, 201.0, 101.0] {
            assert!(!allowed_page_zoom(percent));
        }
        let command = read(br#"{"id":1,"op":"page-zoom","viewId":"v","pageZoomPercent":125}"#)
            .unwrap()
            .unwrap();
        assert_eq!(command.page_zoom_percent, Some(125.0));
        let nav = read(br#"{"id":2,"op":"nav","viewId":"v","action":"back"}"#).unwrap().unwrap();
        assert_eq!(nav.action.as_deref(), Some("back"));
    }

    #[test]
    fn history_uses_the_final_document_and_routes_popups_through_their_owner() {
        let url = "http://127.0.0.1:4000/Final?Case=Keep#fragment";
        let message =
            history_message("7:tab:1", "7:tab:1:popup:1", url, "Popup title", true).unwrap();
        assert_eq!(
            message,
            serde_json::json!({
                "event": "visited", "viewId": "7:tab:1", "sourceViewId": "7:tab:1:popup:1", "url": url, "title": "Popup title"
            })
        );
        let message = history_message("7:tab:1", "7:tab:1", url, "Changed title", false).unwrap();
        assert_eq!(message["event"], "title-updated");
        assert_eq!(message["title"], "Changed title");
        assert_eq!(message["sourceViewId"], "7:tab:1");
        for url in ["about:blank", "", "file:///tmp/preview.html", "edge-error://error"] {
            assert!(history_message("7:tab:1", "7:tab:1", url, "Ignored", true).is_none());
            assert!(history_message("7:tab:1", "7:tab:1", url, "Ignored", false).is_none());
        }
    }

    #[test]
    fn history_messages_carry_only_http_documents_and_bounded_titles() {
        let visit =
            history_message("tab", "popup", "https://example.test/", "Title", true).unwrap();
        assert_eq!(visit["event"], "visited");
        assert_eq!(
            (visit["viewId"].as_str(), visit["sourceViewId"].as_str()),
            (Some("tab"), Some("popup"))
        );
        let title =
            history_message("tab", "tab", "http://x.test/", &"t".repeat(5000), false).unwrap();
        assert_eq!(title["event"], "title-updated");
        assert_eq!(title["title"].as_str().unwrap().chars().count(), 4096);
        for url in ["about:blank", "file:///x", "data:text/html,x"] {
            assert!(history_message("tab", "tab", url, "", true).is_none());
        }
    }

    #[test]
    fn annotation_previews_are_pixel_bounded() {
        assert!(annotation_preview_size_allowed(4096, 4096));
        assert!(!annotation_preview_size_allowed(4097, 4096));
        assert!(!annotation_preview_size_allowed(0, 10));
        assert!(!annotation_preview_size_allowed(i64::MAX, 2));
    }

    #[test]
    fn worlds_points_and_screenshot_sizes_are_bounded() {
        assert!(allowed_world("skiff-annotation:1"));
        assert!(!allowed_world("page"));
        assert!(!allowed_world(""));
        assert!(!allowed_world("has space"));
        assert!(allowed_point(-10.0, 5.0));
        assert!(!allowed_point(f64::NAN, 0.0));
        assert!(!allowed_point(2.0e6, 0.0));
        let rect = Bounds { x: 0.0, y: 0.0, width: 100.0, height: 50.0 };
        assert_eq!(screenshot_pixels(&rect, 2.0, 1.0), Some((200, 100)));
        assert_eq!(screenshot_pixels(&rect, 2.0, 0.5), Some((100, 50)));
        assert_eq!(screenshot_pixels(&rect, 2.0, 0.001), Some((1, 1)));
        assert_eq!(screenshot_pixels(&rect, 2.0, 1.5), None);
        assert_eq!(screenshot_pixels(&Bounds { width: 0.0, ..rect }, 2.0, 1.0), None);
        let huge = Bounds { x: 0.0, y: 0.0, width: 8000.0, height: 8000.0 };
        assert_eq!(screenshot_pixels(&huge, 1.0, 1.0), None);
        let shot = |format: Option<&str>, quality| {
            let format = format.map(str::to_string);
            Screenshot::new(
                &Command { rect: Some(rect), format, quality, ..Command::default() },
                2.0,
            )
        };
        let plain = shot(None, None).unwrap();
        assert!(plain.png && (plain.width, plain.height) == (200, 100));
        assert!(!shot(Some("jpeg"), Some(50.0)).unwrap().png);
        assert!(shot(Some("webp"), None).is_err());
        assert!(shot(None, Some(f64::NAN)).is_err());
        assert!(Screenshot::new(&Command::default(), 1.0).is_err());
    }

    #[test]
    fn gates_new_documents_on_another_host_only() {
        assert!(gate_navigation("about:blank", "https://example.com/", true));
        assert!(gate_navigation("", "https://example.com/", true));
        assert!(gate_navigation("https://google.com/", "https://mail.google.com/", true));
        assert!(gate_navigation("https://a.test/", "http://b.test/form", true));
        assert!(!gate_navigation("https://a.test/x", "https://A.test:8443/y", true));
        assert!(!gate_navigation("https://a.test/", "https://b.test/", false));
        assert!(!gate_navigation("https://a.test/", "about:blank", true));
        assert!(!gate_navigation("https://a.test/", "data:text/html,x", true));
        assert!(!gate_navigation("https://a.test/", "file:///C:/x.html", true));
    }

    #[test]
    fn approved_origins_preserve_return_posts_without_authorizing_other_origins() {
        let mut approvals = NavigationApprovals::default();
        approvals.allow("https://portal.test/start?query=value").unwrap();
        assert!(approvals.contains("https://PORTAL.test:443/return"));
        for target in [
            "http://portal.test/return",
            "https://portal.test:8443/return",
            "https://child.portal.test/return",
            "https://portal.test.other.test/return",
            "https://other.test/",
            "about:blank",
            "file:///synthetic",
        ] {
            assert!(!approvals.contains(target));
        }
        assert!(!NavigationApprovals::default().contains("https://portal.test/return"));
        approvals.clear();
        assert!(!approvals.contains("https://portal.test/return"));
    }

    #[test]
    fn origin_approvals_are_bounded_and_reject_non_web_urls() {
        let mut approvals = NavigationApprovals::default();
        for value in ["invalid", "about:blank", "file:///synthetic", "data:text/html,test"] {
            assert!(approvals.allow(value).is_err());
        }
        for index in 0..256 {
            approvals.allow(&format!("https://site{index}.test/")).unwrap();
        }
        assert!(approvals.allow("https://extra.test/").is_err());
        assert!(approvals.allow("https://site0.test/new").is_ok());
        approvals.clear();
        assert!(approvals.allow("https://extra.test/").is_ok());
    }

    #[test]
    fn gate_commands_parse() {
        let open: Command = serde_json::from_str(
            r#"{"id":1,"op":"open","viewId":"7:tab:1","url":"https://a.test/","navigationGate":true}"#,
        )
        .unwrap();
        assert_eq!(open.navigation_gate, Some(true));
        let decision: Command = serde_json::from_str(
            r#"{"id":2,"op":"navigation-decision","viewId":"7:tab:1","gateId":3,"allow":false}"#,
        )
        .unwrap();
        assert_eq!((decision.gate_id, decision.allow), (Some(3), Some(false)));
    }

    #[test]
    fn gate_switches_and_approvals_parse() {
        let open: Command = serde_json::from_str(
            r#"{"id":1,"op":"open","viewId":"7:tab:1","url":"https://a.test/","parent":"1","navigationGate":true}"#,
        )
        .unwrap();
        assert_eq!(open.navigation_gate, Some(true));
        let toggle: Command = serde_json::from_str(
            r#"{"id":2,"op":"navigation-gate","viewId":"7:tab:1","navigationGate":false}"#,
        )
        .unwrap();
        assert_eq!(toggle.navigation_gate, Some(false));
        let resume: Command = serde_json::from_str(
            r#"{"id":3,"op":"navigate","viewId":"7:tab:1","url":"https://b.test/","approved":true}"#,
        )
        .unwrap();
        assert_eq!(resume.approved, Some(true));
    }

    #[test]
    fn browser_chords_take_the_platforms_shortcut_key_alone() {
        let primary = Modifiers { primary: true, ..Modifiers::default() };
        let shift = Modifiers { shift: true, ..primary };
        for (key, keys, expected) in [
            ('w', primary, Some(Shortcut::Close)),
            ('W', shift, Some(Shortcut::Close)),
            ('t', primary, Some(Shortcut::OpenMenu)),
            ('T', shift, Some(Shortcut::ReopenClosed)),
            ('l', primary, Some(Shortcut::FocusAddress)),
            ('L', shift, None),
            ('c', primary, None),
            ('1', primary, Some(Shortcut::Tab(1))),
            ('9', primary, Some(Shortcut::Tab(9))),
            ('0', primary, None),
            ('1', shift, None),
        ] {
            assert_eq!(shortcut(key, keys, true), expected, "{key} {keys:?}");
            for keys in [Modifiers { primary: false, ..keys }, Modifiers { other: true, ..keys }] {
                assert_eq!(shortcut(key, keys, true), None, "{key} {keys:?}");
            }
        }
        assert_eq!(shortcut('1', primary, false), None);
        assert_eq!(
            Shortcut::FocusAddress.message("tab"),
            serde_json::json!({ "event": "focus-address-requested", "viewId": "tab" })
        );
        assert_eq!(
            Shortcut::Tab(3).message("tab"),
            serde_json::json!({ "event": "tab-shortcut-requested", "viewId": "tab", "digit": 3 })
        );
    }

    #[test]
    fn a_held_shortcut_key_is_reported_until_released_or_used() {
        assert_eq!(tab_modifier_report(Some(true), false), Some(true));
        assert_eq!(tab_modifier_report(Some(true), true), None);
        assert_eq!(tab_modifier_report(Some(false), true), Some(false));
        assert_eq!(tab_modifier_report(Some(false), false), None);
        assert_eq!(tab_modifier_report(None, true), Some(false));
        assert_eq!(tab_modifier_report(None, false), None);
    }

    #[test]
    fn messages_stay_within_frame_limits_except_correlated_captures() {
        let reply = |size| serde_json::json!({ "id": 9, "ok": true, "result": "x".repeat(size) });
        let large = reply(2 * MAX_TRANSPORT_BYTES);
        let rejected: Value = serde_json::from_str(&encode(&large, false).unwrap()).unwrap();
        assert_eq!((rejected["id"].as_u64(), rejected["ok"].as_bool()), (Some(9), Some(false)));
        assert_eq!(rejected["reason"], "invalid");
        assert!(encode(&large, true).unwrap().len() > MAX_TRANSPORT_BYTES);
        assert!(encode(&reply(MAX_CAPTURE_REPLY_BYTES), true).unwrap().len() < 256);
        let event =
            serde_json::json!({ "event": "state", "title": "x".repeat(2 * MAX_TRANSPORT_BYTES) });
        assert_eq!(encode(&event, true), None);
        let small = serde_json::json!({ "id": 3, "ok": true });
        assert_eq!(encode(&small, false), Some(small.to_string()));
    }

    #[test]
    fn navigation_state_titles_are_bounded_without_splitting_unicode() {
        assert_eq!(wire_title("Fixture"), "Fixture");
        assert_eq!(wire_title(""), "");
        let title = "\u{1f980}".repeat(5000);
        let bounded = wire_title(&title);
        assert_eq!(bounded.chars().count(), 4096);
        assert_eq!(bounded.len(), 16384);
        assert_eq!(bounded, "\u{1f980}".repeat(4096));
    }
}
