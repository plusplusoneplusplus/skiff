use crate::windows::{
    cleanup::complete_cleanup,
    devtools,
    history::HistoryNavigation,
    protocol::{self, allowed_document, allowed_url, allowed_view_id, Command, ViewBounds},
};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    rc::{Rc, Weak},
    sync::mpsc,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::{
            GetMonitorInfoW, GetSysColorBrush, MonitorFromWindow, ScreenToClient, COLOR_WINDOW,
            MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::{
            Com::{StructuredStorage::CreateStreamOnHGlobal, *},
            Threading::*,
        },
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SHIFT, VK_TAB,
            },
            WindowsAndMessaging::*,
        },
    },
};

type HostResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Result<T> = windows::core::Result<T>;
type State = Rc<RefCell<Host>>;
mod calls;
mod cdp;
mod cookies;
mod events;
mod gate;
mod images;
mod layout;
#[path = "native_downloads.rs"]
mod native_downloads;
mod page;
mod start;

use cdp::*;
use events::*;
use layout::*;
use start::*;

thread_local! { static WINDOWS: RefCell<HashMap<usize, Weak<View>>> = RefCell::new(HashMap::new()); }

struct Host {
    environment: Option<ICoreWebView2Environment>,
    views: HashMap<String, Rc<View>>,
    profile_view: Option<Rc<View>>,
    pending: Vec<Command>,
    initializing: bool,
    profile: HSTRING,
    _lock: File,
    next_popup: u64,
    downloads: native_downloads::Downloads,
}

impl Drop for Host {
    fn drop(&mut self) {
        native_downloads::cancel_all(&self.downloads);
    }
}

struct View {
    id: String,
    root_id: String,
    parent: HWND,
    window: HWND,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    history: RefCell<HistoryNavigation>,
    closed: Cell<bool>,
    controller_disposed: Cell<bool>,
    closing: Cell<bool>,
    download_starting_token: Cell<Option<i64>>,
    requested: RefCell<String>,
    error: RefCell<Option<(String, String)>>,
    bounds: Cell<Option<ViewBounds>>,
    popup: bool,
    announced: Cell<bool>,
    host: Weak<RefCell<Host>>,
    fullscreen_window: Cell<Option<(RECT, isize)>>,
    page_zoom_percent: Cell<f64>,
    click_once_enabled: bool,
    activation_url: RefCell<Option<String>>,
    control_turn: RefCell<Option<String>>,
    control_chrome: Cell<Option<(HWND, HWND)>>,
    cdp_subscriptions: RefCell<HashMap<String, (ICoreWebView2DevToolsProtocolEventReceiver, i64)>>,
    cdp_sessions: RefCell<protocol::CdpSessions>,
    cdp_error: RefCell<Option<String>>,
    navigation_gate: Cell<bool>,
    /// The owning window enabled Ctrl+1–9 tab switching.
    tab_shortcuts: Cell<bool>,
    /// A forwarded Ctrl hold that has not been reported released yet.
    tab_modifier_held: Cell<bool>,
    gate_approvals: RefCell<protocol::NavigationApprovals>,
    /// Addresses the gate cancelled, by gate id, waiting for `navigation-decision`.
    held_gates: RefCell<Vec<(u64, String)>>,
    /// Current document's PNG icon data URL; cleared when a new document starts.
    favicon: RefCell<Option<String>>,
    /// Superseded documents and icon requests cannot publish a late icon.
    favicon_generation: Cell<u64>,
    /// Keeps the page drawing while the view has no place on screen.
    background: Cell<bool>,
    /// The page has the keyboard.
    focused: Cell<bool>,
    /// `input` holds the mouse button down.
    mouse_pressed: Cell<bool>,
    /// The last failed load was refused for its certificate.
    certificate_error: Cell<bool>,
    frames: RefCell<Option<page::Frames>>,
}

impl View {
    fn navigate(&self, action: impl FnOnce() -> Result<()>) -> Result<()> {
        self.history.borrow_mut().requested();
        let result = action();
        if result.is_err() {
            self.history.borrow_mut().invalidate();
        }
        // Publish pending navigation before acknowledging the command, even if
        // NavigationStarting has not arrived yet.
        self.push();
        result
    }

    fn source(&self) -> Result<String> {
        let mut url = PWSTR::null();
        unsafe { self.webview.Source(&mut url)? };
        Ok(CoTaskMemPWSTR::from(url).to_string())
    }

    fn snapshot(&self) -> Result<serde_json::Value> {
        let url = self.source()?;
        let mut title = PWSTR::null();
        let mut back = BOOL(0);
        let mut forward = BOOL(0);
        unsafe {
            self.webview.DocumentTitle(&mut title)?;
            self.webview.CanGoBack(&mut back)?;
            self.webview.CanGoForward(&mut forward)?;
        }
        let title = protocol::wire_title(&CoTaskMemPWSTR::from(title).to_string());
        let error = self.error.borrow();
        let mut state = json!({
            "viewId": self.id, "engine": "webview2",
            "url": if error.is_some() || url.is_empty() { self.requested.borrow().clone() } else { url },
            "title": if error.is_some() { String::new() } else { title },
            "canGoBack": back.as_bool(), "canGoForward": forward.as_bool(), "loading": self.history.borrow().loading()
        });
        if let Some((code, message)) = error.as_ref() {
            state["errorCode"] = json!(code);
            state["error"] = json!(message);
        } else if let Some(favicon) = self.favicon.borrow().as_ref() {
            state["favicon"] = json!(favicon);
        }
        Ok(state)
    }

    fn push(&self) {
        if self.closed.get() {
            return;
        }
        match self.snapshot() {
            Ok(state) => {
                protocol::emit(json!({ "event": "state", "viewId": self.id, "state": state }))
            }
            Err(error) => self.fail("runtime-crashed", error.to_string()),
        }
    }

    fn push_history(&self, visit: bool) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        let url = self.source()?;
        let mut title = PWSTR::null();
        unsafe {
            self.webview.DocumentTitle(&mut title)?;
        }
        let title = CoTaskMemPWSTR::from(title).to_string();
        // Popups report their own document through the owning tab, never its snapshot.
        if let Some(message) =
            protocol::history_message(&self.root_id, &self.id, &url, &title, visit)
        {
            protocol::emit(message);
        }
        Ok(())
    }

    fn fail(&self, code: &str, message: String) {
        if self.closed.get() {
            return;
        }
        self.history.borrow_mut().invalidate();
        if code == "runtime-crashed" {
            if let Some(host) = self.host.upgrade() {
                let downloads = host.borrow().downloads.clone();
                native_downloads::cancel_view(&downloads, self, true);
            }
            if let Err(error) = self.clear_cdp_subscriptions() {
                eprintln!("WebView2 CDP cleanup failed: {error}");
            }
        }
        *self.error.borrow_mut() = Some((code.to_string(), message.clone()));
        if code == "runtime-crashed" {
            self.stop_frames();
        }
        protocol::emit(json!({ "event": "state", "viewId": self.id, "state": {
            "viewId": self.id, "engine": "webview2", "url": self.requested.borrow().clone(), "title": "",
            "canGoBack": false, "canGoForward": false, "loading": false, "error": message, "errorCode": code
        }}));
        if self.popup && code == "runtime-crashed" {
            if let Err(error) = self.close() {
                eprintln!("WebView2 crashed popup cleanup failed: {error}");
            }
        } else if !self.popup {
            if let Err(error) = self.close_popups() {
                eprintln!("WebView2 crashed popup cleanup failed: {error}");
            }
        }
    }

    /// A user can see this view and is the one using it.
    fn can_ask(&self) -> bool {
        !self.closed.get()
            && (self.popup || self.bounds.get().is_some())
            && !self.navigation_gate.get()
    }

    fn load(&self, url: &str) -> Result<()> {
        *self.requested.borrow_mut() = url.to_string();
        *self.error.borrow_mut() = None;
        self.navigate(|| unsafe { self.webview.Navigate(&HSTRING::from(url)) })
    }

    fn close_popups(&self) -> Result<()> {
        if let Some(host) = self.host.upgrade() {
            let popups: Vec<_> = host
                .borrow()
                .views
                .values()
                .filter(|view| view.popup && view.root_id == self.id)
                .cloned()
                .collect();
            return complete_cleanup(popups.iter().map(|popup| popup.close()));
        }
        Ok(())
    }

    fn close(&self) -> Result<()> {
        if self.closed.replace(true) {
            return Ok(());
        }
        self.closing.set(true);
        if let Some(host) = self.host.upgrade() {
            let mut host = host.borrow_mut();
            if host.views.get(&self.id).is_some_and(|current| std::ptr::eq(current.as_ref(), self))
            {
                host.views.remove(&self.id);
            }
        }
        let popups = if self.popup { Ok(()) } else { self.close_popups() };
        if self.popup && self.announced.replace(false) {
            protocol::emit(
                json!({ "event": "popup-closed", "viewId": self.id, "rootId": self.root_id }),
            );
        }
        WINDOWS.with(|windows| windows.borrow_mut().remove(&(self.window.0 as usize)));
        self.stop_frames();
        let subscriptions = self.clear_cdp_subscriptions();
        let downloads = self.host.upgrade().map(|host| host.borrow().downloads.clone());
        if let Some(downloads) = &downloads {
            native_downloads::cancel_view(downloads, self, true);
        }
        let download_subscription = unsafe {
            self.download_starting_token.take().map_or(Ok(()), |token| {
                self.webview.cast::<ICoreWebView2_4>()?.remove_DownloadStarting(token)
            })
        };
        self.closing.set(false);
        if downloads.as_ref().is_some_and(|downloads| native_downloads::retains(downloads, self)) {
            // Approved transfers outlive their UI tab. Detach the hidden host HWND so an
            // Electron parent-window shutdown cannot destroy the retained controller.
            let hidden = unsafe {
                (|| {
                    self.controller.SetIsVisible(false)?;
                    let _ = ShowWindow(self.window, SW_HIDE);
                    SetLastError(WIN32_ERROR(0));
                    let previous_style =
                        SetWindowLongPtrW(self.window, GWL_STYLE, WS_POPUP.0 as isize);
                    if previous_style == 0 && GetLastError().0 != 0 {
                        return Err(windows::core::Error::from_thread());
                    }
                    SetLastError(WIN32_ERROR(0));
                    let reparented = SetParent(self.window, None);
                    // A top-level/owned HWND can have a null previous parent on success.
                    if reparented.is_err() && GetLastError().0 != 0 {
                        return reparented.map(|_| ());
                    }
                    if GetWindowLongPtrW(self.window, GWL_HWNDPARENT) != 0 {
                        SetLastError(WIN32_ERROR(0));
                        let previous_owner = SetWindowLongPtrW(self.window, GWL_HWNDPARENT, 0);
                        if previous_owner == 0 && GetLastError().0 != 0 {
                            return Err(windows::core::Error::from_thread());
                        }
                    }
                    Ok(())
                })()
            };
            if hidden.is_ok() {
                return complete_cleanup([popups, subscriptions, download_subscription, hidden]);
            }
            native_downloads::cancel_view(downloads.as_ref().unwrap(), self, false);
            return complete_cleanup([
                popups,
                subscriptions,
                download_subscription,
                hidden,
                self.dispose_controller(),
            ]);
        }
        complete_cleanup([popups, subscriptions, download_subscription, self.dispose_controller()])
    }

    fn dispose_controller(&self) -> Result<()> {
        if self.controller_disposed.replace(true) {
            return Ok(());
        }
        unsafe {
            let controller = self.controller.Close();
            let window = if IsWindow(Some(self.window)).as_bool() {
                DestroyWindow(self.window)
            } else {
                Ok(())
            };
            complete_cleanup([controller, window])
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("WebView2 controller cleanup failed: {error}");
        }
    }
}

fn runtime_available() -> bool {
    let mut version = PWSTR::null();
    let result = unsafe { GetAvailableCoreWebView2BrowserVersionString(None, &mut version) };
    let version = CoTaskMemPWSTR::from(version);
    result.is_ok() && !version.to_string().is_empty()
}

pub fn run() -> HostResult<()> {
    if std::env::args().any(|arg| arg == "--check") {
        protocol::emit(if runtime_available() {
            json!({ "available": true })
        } else {
            json!({ "available": false, "reason": "missing-runtime", "message": "Install the Microsoft Edge WebView2 Runtime, then retry. No runtime is installed automatically." })
        });
        return Ok(());
    }
    if !runtime_available() {
        protocol::failure(
            0,
            "missing-runtime",
            "Install the Microsoft Edge WebView2 Runtime, then retry.",
        );
        return Ok(());
    }
    let profile = std::env::args().nth(1).ok_or("Missing profile directory")?;
    std::fs::create_dir_all(&profile)?;
    // A Windows share-mode lock is released by the OS even after a host crash.
    let lock = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(Path::new(&profile).join(".skiff-profile-lock"))
    {
        Ok(lock) => lock,
        Err(error) => {
            protocol::failure(0, "profile-locked", format!("Close the other desktop process using this browser profile, then retry: {error}"));
            return Ok(());
        }
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: w!("SkiffBrowserHost"),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
    }
    let state = Rc::new(RefCell::new(Host {
        environment: None,
        views: HashMap::new(),
        profile_view: None,
        pending: Vec::new(),
        initializing: false,
        profile: HSTRING::from(profile),
        _lock: lock,
        next_popup: 0,
        downloads: Rc::new(RefCell::new(HashMap::new())),
    }));
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            match protocol::read_command(&mut input) {
                Ok(Some(Ok(command))) => {
                    if tx.send(command).is_err() {
                        break;
                    }
                    unsafe {
                        if PostThreadMessageW(thread_id, WM_APP, WPARAM(0), LPARAM(0)).is_err() {
                            break;
                        }
                    }
                }
                Ok(Some(Err(rejected))) => protocol::emit(skiff::transport::rejection(&rejected)),
                Ok(None) => break,
                Err(error) => {
                    eprintln!("Browser command input failed: {error}");
                    break;
                }
            }
        }
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    });
    let timer = unsafe { SetTimer(None, 0, 1000, None) };
    if timer == 0 {
        return Err(windows::core::Error::from_thread().into());
    }
    protocol::emit(protocol::ready("webview2"));
    let mut pump_error = None;
    loop {
        if protocol::output_failed() {
            pump_error = Some(windows::core::Error::from(E_FAIL));
            break;
        }
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if result == -1 {
            pump_error = Some(windows::core::Error::from_thread());
            break;
        }
        if result == 0 {
            break;
        }
        if msg.message == WM_TIMER && msg.wParam.0 == timer {
            let downloads = state.borrow().downloads.clone();
            native_downloads::tick(&downloads);
        } else if msg.message == WM_APP {
            while let Ok(command) = rx.try_recv() {
                dispatch(&state, command);
            }
        } else {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_TAB.0 as usize {
                let view = state
                    .borrow()
                    .views
                    .values()
                    .find(|view| {
                        view.control_turn.borrow().is_some()
                            && view
                                .control_chrome
                                .get()
                                .is_some_and(|(_, button)| button == msg.hwnd)
                    })
                    .cloned();
                if let Some(view) = view {
                    let reason = if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 {
                        COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS
                    } else {
                        COREWEBVIEW2_MOVE_FOCUS_REASON_NEXT
                    };
                    if let Err(error) = unsafe { view.controller.MoveFocus(reason) } {
                        view.fail("runtime-crashed", error.to_string());
                    }
                    continue;
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    unsafe {
        let _ = KillTimer(None, timer);
    }
    let downloads = state.borrow().downloads.clone();
    native_downloads::cancel_all(&downloads);
    let views = std::mem::take(&mut state.borrow_mut().views);
    let views_cleanup = complete_cleanup(views.values().map(|view| view.close()));
    drop(views);
    let profile_view = state.borrow_mut().profile_view.take();
    let profile_cleanup = profile_view.map_or(Ok(()), |view| view.close());
    state.borrow_mut().environment = None;
    unsafe {
        CoUninitialize();
    }
    complete_cleanup([views_cleanup, profile_cleanup])?;
    if let Some(error) = pump_error {
        return Err(error.into());
    }
    Ok(())
}

fn dispatch(state: &State, command: Command) {
    if command.op == "download-decide" || command.op == "download-action" {
        let downloads = state.borrow().downloads.clone();
        match native_downloads::command(&downloads, &command) {
            Ok(()) => protocol::success(command.id),
            Err(_) => protocol::failure(
                command.id,
                "invalid",
                "The native download command was rejected.",
            ),
        }
        return;
    }
    if command.op == "quit" {
        protocol::success(command.id);
        unsafe {
            PostQuitMessage(0);
        }
        return;
    }
    if command.op == "open" || command.op == "clear" || command.op == "import-profile-cookies" {
        if command.op == "clear" {
            let downloads = state.borrow().downloads.clone();
            native_downloads::cancel_all(&downloads);
        }
        if command.op == "open"
            && (!command.url.as_deref().is_some_and(|url| allowed_url(url, true))
                || command.view_id.as_ref().is_none_or(|id| !allowed_view_id(id)))
        {
            protocol::failure(
                command.id,
                "invalid",
                "A browser view id and HTTP(S) URL are required.",
            );
            return;
        }
        if state.borrow().environment.is_some() {
            start_controller(state, command, None);
        } else {
            state.borrow_mut().pending.push(command);
            if !state.borrow().initializing {
                start_environment(state);
            }
        }
        return;
    }
    if cookies::is_read(&command.op) {
        cookies::read(state, command);
        return;
    }
    let view = command.view_id.as_ref().and_then(|id| state.borrow().views.get(id).cloned());
    if command.op == "close" {
        let id = command.view_id.as_deref().unwrap_or_default();
        // Cancel queued startup without creating a late native controller.
        let mut host = state.borrow_mut();
        let pending = std::mem::take(&mut host.pending);
        for pending in pending {
            if pending.view_id.as_deref() == Some(id) {
                protocol::failure(pending.id, "not-found", "Browser tab closed during startup.");
            } else {
                host.pending.push(pending);
            }
        }
        let removed: Vec<_> = host
            .views
            .values()
            .filter(|view| view.id == id || view.root_id == id)
            .cloned()
            .collect();
        for view in &removed {
            host.views.remove(&view.id);
        }
        drop(host);
        if let Err(error) = complete_cleanup(removed.iter().map(|view| view.close())) {
            protocol::failure(command.id, "runtime-crashed", error);
            return;
        }
        protocol::success(command.id);
        return;
    }
    let Some(view) = view else {
        protocol::failure(command.id, "not-found", "Browser view not found.");
        return;
    };
    if view.closed.get() {
        protocol::failure(command.id, "not-found", "Browser view is closed.");
        return;
    }
    if (command.op == "cdp"
        || command.op == "capture-annotation"
        || matches!(command.op.as_str(), "evaluate" | "frames" | "input" | "screenshot")
        || command.op == "cdp-subscribe" && command.enabled == Some(true))
        && view.error.borrow().as_ref().is_some_and(|(code, _)| code == "runtime-crashed")
    {
        protocol::failure(command.id, "runtime-crashed", "Browser page crashed.");
        return;
    }
    if let Some(outcome) = view.page_command(&command) {
        match outcome {
            Ok(None) => {}
            Ok(result) => protocol::reply(command.id, result),
            Err(message) => protocol::failure(command.id, "invalid", message),
        }
        return;
    }
    if command.op == "capture-annotation" {
        if command.session_id.is_some() {
            protocol::failure(command.id, "invalid", "Annotation capture requires a root tab.");
        } else if let Err(error) = view.capture_annotation(command.id) {
            protocol::failure(command.id, "invalid", error);
        }
        return;
    }
    if command.op == "cdp-subscribe" {
        let (Some(method), Some(enabled)) = (command.method.as_deref(), command.enabled) else {
            protocol::failure(
                command.id,
                "invalid",
                "CDP subscription requires an allowlisted event and enabled flag.",
            );
            return;
        };
        if !protocol::CDP_EVENTS.contains(&method) || command.session_id.is_some() {
            protocol::failure(
                command.id,
                "invalid",
                "CDP subscription requires an allowlisted root event.",
            );
            return;
        }
        if enabled && view.webview.cast::<ICoreWebView2_11>().is_err() {
            protocol::failure(command.id, "native-unavailable", "unsupported-runtime: frame control requires WebView2 session-qualified CDP; selected engine unchanged.");
            return;
        }
        match view.cdp_subscribe(method, enabled) {
            Ok(()) => protocol::success(command.id),
            Err(error) => protocol::failure(command.id, "native-unavailable", format!("unsupported-runtime: frame control requires WebView2 CDP events; selected engine unchanged ({error}).")),
        }
        return;
    }
    if command.op == "cdp" {
        let Some((method, params)) = protocol::cdp_arguments(&command) else {
            protocol::failure(
                command.id,
                "invalid",
                "CDP requires Domain.command and object params.",
            );
            return;
        };
        if let Some(message) = view.cdp_error.borrow().as_ref() {
            protocol::failure(command.id, "invalid", message);
            return;
        }
        if command.session_id.as_deref().is_some_and(|id| !view.cdp_sessions.borrow().contains(id))
        {
            protocol::failure(
                command.id,
                "invalid",
                "Browser frame session does not belong to this view.",
            );
            return;
        }
        let id = command.id;
        let weak = Rc::downgrade(&view);
        let session_id = command.session_id.clone();
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
                if weak.upgrade().is_none_or(|view| {
                    view.closed.get()
                        || session_id
                            .as_deref()
                            .is_some_and(|id| !view.cdp_sessions.borrow().contains(id))
                }) {
                    protocol::failure(
                        id,
                        "not-found",
                        "Browser tab or frame session closed during CDP command.",
                    );
                } else if let Err(error) = result {
                    protocol::failure(id, "invalid", error);
                } else {
                    match protocol::cdp_response(id, &json) {
                        Ok(response) => protocol::emit(response),
                        Err(error) => protocol::failure(id, "invalid", error),
                    }
                }
                Ok(())
            }));
        let result = unsafe {
            if let Some(session) = command.session_id.as_deref() {
                match view.webview.cast::<ICoreWebView2_11>() {
                    Ok(webview) => webview.CallDevToolsProtocolMethodForSession(
                        &HSTRING::from(session),
                        &HSTRING::from(method),
                        &HSTRING::from(params),
                        &handler,
                    ),
                    Err(_) => {
                        protocol::failure(id, "native-unavailable", "unsupported-runtime: frame control requires WebView2 session-qualified CDP; selected engine unchanged.");
                        return;
                    }
                }
            } else {
                view.webview.CallDevToolsProtocolMethod(
                    &HSTRING::from(method),
                    &HSTRING::from(params),
                    &handler,
                )
            }
        };
        if let Err(error) = result {
            protocol::failure(id, "invalid", error);
        }
        return;
    }
    if command.op == "import-cookies" {
        let result = cookies::import(&view, command.cookies.as_deref().unwrap_or_default());
        match result {
            Ok(()) => protocol::success(command.id),
            Err(_) => protocol::failure(
                command.id,
                "invalid",
                "Cookie import failed. Some cookies may have been added.",
            ),
        }
        return;
    }
    let result = unsafe {
        match command.op.as_str() {
            "control-activity" => view.control_activity(command.turn_id),
            "navigation-gate" => match command.navigation_gate {
                Some(enabled) if !view.closed.get() => {
                    view.navigation_gate.set(enabled);
                    if !enabled {
                        view.gate_approvals.borrow_mut().clear();
                    }
                    Ok(())
                }
                _ => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "navigation-decision" => match (command.gate_id, command.allow) {
                (Some(id), Some(allow)) => view.decide_gate(id, allow),
                _ => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            // A child window shows, hides and closes with its parent by itself.
            "parent" => match command.visible {
                Some(_) => Ok(()),
                None => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "tab-shortcuts" => match command.tab_shortcuts {
                Some(enabled) if !view.closed.get() => {
                    view.tab_shortcuts.set(enabled);
                    if !enabled && view.tab_modifier_held.replace(false) {
                        protocol::emit(
                            json!({ "event": "tab-modifier", "viewId": view.id, "held": false }),
                        );
                    }
                    Ok(())
                }
                _ => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "page-zoom" => {
                if let Some(percent) = command
                    .page_zoom_percent
                    .filter(|percent| protocol::allowed_page_zoom(*percent))
                {
                    view.controller
                        .SetZoomFactor(percent / 100.0)
                        .map(|_| view.page_zoom_percent.set(percent))
                } else {
                    Err(windows::core::Error::from(E_INVALIDARG))
                }
            }
            "navigate" => match command.url.filter(|url| allowed_url(url, false)) {
                Some(url) if command.approved == Some(true) => view.load_approved(&url),
                Some(url) => view.load(&url),
                None => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "nav" => match command.action.as_deref() {
                Some("back") => {
                    let mut available = BOOL(0);
                    view.webview.CanGoBack(&mut available).and_then(|_| {
                        if available.as_bool() {
                            view.navigate(|| view.webview.GoBack())
                        } else {
                            Ok(())
                        }
                    })
                }
                Some("forward") => {
                    let mut available = BOOL(0);
                    view.webview.CanGoForward(&mut available).and_then(|_| {
                        if available.as_bool() {
                            view.navigate(|| view.webview.GoForward())
                        } else {
                            Ok(())
                        }
                    })
                }
                Some("stop") => {
                    view.history.borrow_mut().stop();
                    let result = view.webview.Stop();
                    view.push();
                    result
                }
                Some("reload") => {
                    if view.error.borrow().is_some() {
                        view.navigate(|| {
                            view.webview.Navigate(&HSTRING::from(view.requested.borrow().as_str()))
                        })
                    } else {
                        view.navigate(|| view.webview.Reload())
                    }
                }
                _ => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "bounds" => match command.bounds {
                // Main hides a view by giving it no room, too.
                Some(bounds) if bounds.width <= 0.0 || bounds.height <= 0.0 => view.layout(None),
                Some(bounds) if !bounds.valid() => Err(windows::core::Error::from(E_INVALIDARG)),
                bounds => view.layout(bounds),
            },
            "background" => match command.enabled {
                Some(enabled) => {
                    view.background.set(enabled);
                    if view.bounds.get().is_none() && !view.popup {
                        view.layout(None)
                    } else {
                        Ok(())
                    }
                }
                None => Err(windows::core::Error::from(E_INVALIDARG)),
            },
            "print" => {
                if view.can_ask() {
                    view.webview.cast::<ICoreWebView2_16>().and_then(|webview| {
                        webview.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER)
                    })
                } else {
                    Err(windows::core::Error::from(E_INVALIDARG))
                }
            }
            "focus" => {
                if view.popup {
                    let _ = ShowWindow(view.window, SW_RESTORE);
                    let _ = SetForegroundWindow(view.window);
                }
                view.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            "focus-host" => SetFocus(Some(view.parent)).map(|_| ()),
            _ => Err(windows::core::Error::from(E_INVALIDARG)),
        }
    };
    match result {
        Ok(()) => protocol::success(command.id),
        Err(error) => {
            // A refused argument or unknown op is the command's problem, not the page's.
            if protocol::rejected_argument(error.code().0) {
                protocol::failure(command.id, "invalid", "The browser command was rejected.");
                return;
            }
            view.fail("runtime-crashed", error.to_string());
            protocol::failure(command.id, "runtime-crashed", error);
        }
    }
}

type PopupRequest = (ICoreWebView2NewWindowRequestedEventArgs, ICoreWebView2Deferral, Rc<View>);

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let view =
        WINDOWS.with(|windows| windows.borrow().get(&(window.0 as usize)).and_then(Weak::upgrade));
    if let Some(view) = view {
        let result = unsafe {
            match message {
                WM_CLOSE => view.close(),
                WM_SETFOCUS => {
                    view.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                }
                WM_SIZE if view.popup => view.popup_layout(),
                WM_COMMAND if view.popup => {
                    if let Some((_, button)) = view.control_chrome.get() {
                        if lparam.0 == button.0 as isize && wparam.0 == 1 {
                            if let Some(turn_id) = view.control_turn.borrow().as_ref() {
                                protocol::emit(
                                    json!({ "event": "control-stop", "viewId": view.id, "turnId": turn_id }),
                                );
                            }
                        }
                    }
                    Ok(())
                }
                WM_DPICHANGED if view.popup => {
                    let rect = &*(lparam.0 as *const RECT);
                    SetWindowPos(
                        window,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                WM_DPICHANGED => view.layout(view.bounds.get()),
                _ => return DefWindowProcW(window, message, wparam, lparam),
            }
        };
        if let Err(error) = result {
            view.fail("runtime-crashed", error.to_string());
        }
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}
