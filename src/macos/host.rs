use crate::macos::history::HistoryNavigation;
use crate::macos::overlay::{self, Frame, PanelMode, Placement};
use crate::macos::protocol::{self, Command};
use crate::macos::{profile, protocol::availability};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSApplicationDidChangeScreenParametersNotification, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBitmapImageFileType, NSBitmapImageRep, NSButton, NSDeviceRGBColorSpace,
    NSEvent, NSEventModifierFlags, NSEventType, NSFloatingWindowLevel, NSGraphicsContext, NSImage,
    NSImageCompressionFactor, NSMenuItem, NSNormalWindowLevel, NSPanel, NSResponder,
    NSRunningApplication, NSScreen, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification,
    NSWindowNumberListOptions, NSWindowOrderingMode, NSWindowStyleMask, NSWorkspace,
    NSWorkspaceActiveSpaceDidChangeNotification, NSWorkspaceDidActivateApplicationNotification,
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGScrollEventUnit};
use objc2_foundation::{
    NSArray, NSDataBase64EncodingOptions, NSDictionary, NSError, NSHTTPURLResponse,
    NSJSONSerialization, NSJSONWritingOptions, NSKeyValueChangeKey, NSKeyValueObservingOptions,
    NSNotification, NSNotificationCenter, NSNull, NSNumber, NSObject,
    NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSOperationQueue, NSPoint,
    NSProcessInfo, NSRect, NSSize, NSString, NSURLAuthenticationChallenge, NSURLCredential,
    NSURLRequest, NSURLSessionAuthChallengeDisposition, NSURL, NSUUID,
};
use objc2_web_kit::{
    WKContentWorld, WKDownload, WKFrameInfo, WKMediaCaptureType, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKNavigationType, WKOpenPanelParameters, WKPermissionDecision,
    WKScriptMessage, WKScriptMessageHandler, WKSecurityOrigin, WKSnapshotConfiguration,
    WKUIDelegate, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};
use serde_json::json;
use skiff::evaluation;
use skiff::frames::{self, FrameEvent, FrameMessage, FrameTracker};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

mod capture;
mod data;
mod delegate;
mod dialogs;
mod downloads;
mod evaluate;
mod find;
mod gate;
mod input;
mod panel;
mod popups;
mod scripts;

use capture::*;
use data::*;
use delegate::*;
use evaluate::*;
use gate::*;
use input::*;
use panel::*;
use popups::*;
use scripts::*;

pub type HostResult<T> = Result<T, Box<dyn std::error::Error>>;

pub fn macos_major() -> u64 {
    NSProcessInfo::processInfo().operatingSystemVersion().majorVersion.max(0) as u64
}

pub fn run() -> HostResult<()> {
    if std::env::args().any(|arg| arg == "--check") {
        protocol::emit(availability(Some(macos_major())));
        return Ok(());
    }
    let check = availability(Some(macos_major()));
    if check["available"] != true {
        protocol::failure(0, "native-unavailable", check["message"].as_str().unwrap_or_default());
        return Ok(());
    }
    let profile_dir = PathBuf::from(std::env::args().nth(1).ok_or("Missing profile directory")?);
    let _lock = match profile::lock(&profile_dir) {
        Ok(lock) => lock,
        Err(error) => {
            protocol::failure(
                0,
                "profile-locked",
                format!("Close the other desktop process using this browser profile, then retry: {error}"),
            );
            return Ok(());
        }
    };
    let data_store =
        profile::data_store_id(&profile_dir, || NSUUID::UUID().UUIDString().to_string())?;
    let mtm = MainThreadMarker::new().ok_or("WKWebView host must start on the main thread")?;
    DATA_STORE.with(|cell| cell.set(data_store)).map_err(|_| "data store already set")?;
    let app = NSApplication::sharedApplication(mtm);
    // An accessory app has no Dock icon or menu bar and never activates on its own.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    dialogs::install_edit_menu(&app, mtm);
    std::thread::spawn(|| {
        let mut input = io::stdin().lock();
        loop {
            match protocol::read_command(&mut input) {
                Ok(Some(Ok(command))) => {
                    DispatchQueue::main().exec_async(move || dispatch(command))
                }
                Ok(Some(Err(rejected))) => protocol::emit(skiff::transport::rejection(&rejected)),
                Ok(None) => break,
                Err(error) => {
                    eprintln!("Browser command input failed: {error}");
                    break;
                }
            }
        }
        // The desktop closed stdin: stop on the main thread like an explicit quit.
        DispatchQueue::main().exec_async(|| exit_after_cookie_flush(None));
    });
    let _observers = observe_window_environment();
    protocol::emit(protocol::ready("wkwebview"));
    app.run();
    Ok(())
}

/// Web view properties whose changes refresh the state main renders.
const OBSERVED_KEYS: [&str; 5] = ["URL", "title", "canGoBack", "canGoForward", "loading"];

fn url_string(url: Option<&NSURL>) -> String {
    url.and_then(|url| url.absoluteString()).map(|url| url.to_string()).unwrap_or_default()
}

struct View {
    id: String,
    /// The tab a popup belongs to; a tab's own id. History and cleanup follow the root.
    root_id: String,
    /// A page-opened window (sign-in and similar) rather than a tab's overlay panel.
    popup: bool,
    panel: Retained<BrowserPanel>,
    webview: Retained<WKWebView>,
    /// The window's content: the page and the bars above it.
    container: Retained<NSView>,
    find_bar: RefCell<Option<Retained<find::FindBar>>>,
    delegate: Retained<NavigationDelegate>,
    parent_window: Cell<Option<isize>>,
    placement: Cell<Placement>,
    mode: Cell<PanelMode>,
    closed: Cell<bool>,
    history: RefCell<HistoryNavigation>,
    /// WKNavigation objects in flight, mapped to the ids HistoryNavigation tracks.
    navigations: RefCell<Vec<(Retained<WKNavigation>, u64)>>,
    /// Navigations cut off by `stop`; WebKit can still report their start afterwards.
    stopped: RefCell<Vec<Retained<WKNavigation>>>,
    next_navigation: Cell<u64>,
    /// Last URL main or the page asked for; shown while the document is failed.
    requested: RefCell<String>,
    error: RefCell<Option<(String, String)>>,
    /// The failed load was rejected for its server certificate.
    certificate_error: Cell<bool>,
    /// Last state sent to main; KVO and delegate callbacks often repeat it.
    pushed: RefCell<Option<serde_json::Value>>,
    tab_shortcuts: Cell<bool>,
    tab_modifier_held: Cell<bool>,
    /// A synthesized left button press is down; moves become drags.
    mouse_pressed: Cell<bool>,
    /// A provisional load is in flight; a policy check now is for its redirect.
    provisional: Cell<bool>,
    /// The gate compares against these, not the web view URL: WebKit already reports a
    /// pending load's (or redirect's) target as the URL when it asks for a policy.
    /// Last main-frame request let through, and the URL of the last committed document.
    policy_url: RefCell<String>,
    committed_url: RefCell<String>,
    /// A control turn drives this view (or its root): cross-host loads wait for approval.
    navigation_gate: Cell<bool>,
    gate_approvals: RefCell<protocol::NavigationApprovals>,
    /// Policy decisions WebKit is waiting on while main asks for site approval.
    held_gates: RefCell<Vec<HeldGate>>,
    /// Frames reported by the tracking script, with their `WKFrameInfo` for evaluation.
    frames: RefCell<FrameTracker<Retained<WKFrameInfo>>>,
    /// The control turn driving this popup; its "AI controlling" bar shows while set.
    control_turn: RefCell<Option<String>>,
    control_bar: RefCell<Option<Retained<NSView>>>,
    /// Page dialogs waiting for the user.
    dialogs: RefCell<Vec<dialogs::Dialog>>,
}

thread_local! {
    static DATA_STORE: OnceCell<String> = const { OnceCell::new() };
    static STORE: OnceCell<Retained<WKWebsiteDataStore>> = const { OnceCell::new() };
    static VIEWS: RefCell<HashMap<String, Rc<View>>> = RefCell::new(HashMap::new());
    static NEXT_POPUP: Cell<u64> = const { Cell::new(0) };
    static NEXT_GATE: Cell<u64> = const { Cell::new(0) };
    /// Timestamps of recent synthesized key events. WebKit can hand an unhandled key back
    /// to the window; agent keys must never trigger browser chords.
    static SYNTHESIZED_KEYS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    static WORLDS: RefCell<HashMap<String, Retained<WKContentWorld>>> = RefCell::new(HashMap::new());
}

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("browser commands run on the main thread")
}

fn primary_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm).firstObject().map_or(0.0, |screen| screen.frame().size.height)
}

/// Window numbers AppKit lists are the visible windows of all apps on the active Space,
/// so a minimized, hidden or other-Space parent is absent.
fn parent_on_active_space(window: isize, mtm: MainThreadMarker) -> bool {
    NSWindow::windowNumbersWithOptions(NSWindowNumberListOptions::AllApplications, mtm)
        .is_some_and(|numbers| numbers.iter().any(|number| number.integerValue() == window))
}

fn ns_rect(frame: Frame) -> NSRect {
    NSRect::new(NSPoint::new(frame.x, frame.y), NSSize::new(frame.width, frame.height))
}

fn frame_of(rect: NSRect) -> Frame {
    Frame { x: rect.origin.x, y: rect.origin.y, width: rect.size.width, height: rect.size.height }
}

impl View {
    fn apply(&self, mtm: MainThreadMarker) {
        // Popups are ordinary windows the user moves; main does not place them.
        if self.popup {
            return;
        }
        let mut placement = self.placement.get();
        placement.parent_on_active_space =
            self.parent_window.get().is_none_or(|window| parent_on_active_space(window, mtm));
        let mode = overlay::panel_mode(&placement, primary_height(mtm));
        match mode {
            PanelMode::Shown(frame) => {
                placement.last_size = Some((frame.width, frame.height));
                self.set_transparent(false);
                self.panel.setFrame_display(ns_rect(frame), true);
                // Ordering relative to the parent keeps other apps' windows above both.
                match self.parent_window.get() {
                    Some(parent) => {
                        self.panel.orderWindow_relativeTo(NSWindowOrderingMode::Above, parent)
                    }
                    None => self.panel.orderFrontRegardless(),
                }
            }
            PanelMode::Background(frame) => {
                // A background panel must never keep keyboard focus.
                if self.panel.really_key() {
                    self.panel.orderOut(None);
                }
                self.set_transparent(true);
                self.panel.setFrame_display(ns_rect(frame), true);
                self.panel.orderFrontRegardless();
            }
            PanelMode::Hidden => {
                self.panel.orderOut(None);
                self.set_transparent(false);
            }
        }
        if !matches!(mode, PanelMode::Shown(_)) {
            self.panel.ivars().key_allowed.set(false);
        }
        self.placement.set(placement);
        self.mode.set(mode);
    }

    /// Background panels are invisible, click-through and floating above normal windows,
    /// so nothing occludes them and WebKit keeps rendering at full rate.
    fn set_transparent(&self, transparent: bool) {
        self.panel.setAlphaValue(if transparent { 0.0 } else { 1.0 });
        self.panel.setIgnoresMouseEvents(transparent);
        self.panel.setLevel(if transparent { NSFloatingWindowLevel } else { NSNormalWindowLevel });
    }

    fn state(&self, mtm: MainThreadMarker) -> serde_json::Value {
        let frame = overlay::from_appkit(&frame_of(self.panel.frame()), primary_height(mtm));
        json!({
            "mode": if self.popup { "popup" } else { self.mode.get().name() },
            "visible": self.panel.isVisible(),
            "transparent": self.panel.alphaValue() == 0.0,
            "key": self.panel.really_key(),
            "frame": { "x": frame.x, "y": frame.y, "width": frame.width, "height": frame.height },
            "windowNumber": self.panel.windowNumber(),
            "parentOnActiveSpace": self.placement.get().parent_on_active_space,
            "controlBar": self.control_bar.borrow().as_ref().is_some_and(|bar| !bar.isHidden()),
            "findBar": self.find_bar.borrow().is_some(),
            "dialogs": self.dialogs.borrow().len(),
            "sheet": self.panel.attachedSheet().is_some(),
            "pageHeight": self.webview.frame().size.height,
        })
    }

    /// Stacks the control bar, the find bar and the page from the top of the window down.
    fn layout(&self) {
        let size = self.container.bounds().size;
        let active = self.control_turn.borrow().is_some();
        let mut height = protocol::control_bar_height(size.height, active);
        if let Some(bar) = self.control_bar.borrow().as_ref() {
            bar.setFrame(NSRect::new(
                NSPoint::new(0.0, size.height - height),
                NSSize::new(size.width, height),
            ));
            if let Some(button) = bar.subviews().lastObject() {
                let x = (size.width - 84.0).max(0.0);
                button.setFrameOrigin(NSPoint::new(x, 6.0));
            }
            // A hidden Stop button gives the keyboard back to the page.
            if !active && self.focus_within(bar) {
                self.panel.makeFirstResponder(Some(&self.webview));
            }
            bar.setHidden(!active);
        }
        if let Some(bar) = self.find_bar.borrow().as_ref() {
            height += find::FIND_BAR_HEIGHT;
            bar.setFrame(NSRect::new(
                NSPoint::new(0.0, size.height - height),
                NSSize::new(size.width, find::FIND_BAR_HEIGHT),
            ));
            bar.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewMinYMargin,
            );
        }
        self.webview.setFrame(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(size.width, (size.height - height).max(0.0)),
        ));
    }

    fn focus_within(&self, ancestor: &NSView) -> bool {
        self.panel.firstResponder().is_some_and(|responder| {
            responder.downcast_ref::<NSView>().is_some_and(|view| view.isDescendantOf(ancestor))
        })
    }

    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        // WebKit requires every policy handler to be called.
        self.cancel_held_gates();
        self.dismiss_dialogs();
        self.end_find();
        downloads::cancel_view(&self.id);
        if self.popup {
            protocol::emit(
                json!({ "event": "popup-closed", "viewId": self.id, "rootId": self.root_id }),
            );
        } else {
            self.close_popups();
        }
        unsafe {
            self.webview.setNavigationDelegate(None);
            self.webview.setUIDelegate(None);
            for key in OBSERVED_KEYS {
                self.webview.removeObserver_forKeyPath(&self.delegate, &NSString::from_str(key));
            }
            self.webview.stopLoading();
        }
        self.panel.orderOut(None);
        self.panel.close();
    }

    fn navigation_id(&self, navigation: Option<&WKNavigation>) -> u64 {
        let mut navigations = self.navigations.borrow_mut();
        if let Some(navigation) = navigation {
            if let Some((_, id)) =
                navigations.iter().find(|(known, _)| std::ptr::eq(&**known, navigation))
            {
                return *id;
            }
        }
        let id = self.next_navigation.get() + 1;
        self.next_navigation.set(id);
        if let Some(navigation) = navigation {
            // Superseded navigations may never complete; keep the list bounded.
            if navigations.len() >= 16 {
                navigations.remove(0);
            }
            navigations.push((navigation.retain(), id));
        }
        id
    }

    fn started(&self, navigation: Option<&WKNavigation>) {
        if navigation.is_some_and(|navigation| {
            self.stopped.borrow().iter().any(|known| std::ptr::eq(&**known, navigation))
        }) {
            return;
        }
        let id = self.navigation_id(navigation);
        // A new document revokes the old one's unanswered download approvals.
        if !self.provisional.get() {
            downloads::cancel_view(&self.id);
        }
        self.provisional.set(true);
        self.history.borrow_mut().started(id);
        let url = url_string(unsafe { self.webview.URL() }.as_deref());
        if protocol::allowed_url(&url, true) {
            *self.requested.borrow_mut() = url;
        }
        *self.error.borrow_mut() = None;
        self.certificate_error.set(false);
        self.push();
    }

    fn completed(&self, navigation: Option<&WKNavigation>, error: Option<&NSError>) {
        self.provisional.set(false);
        let Some(navigation) = navigation else {
            self.push();
            return;
        };
        let id = {
            let mut navigations = self.navigations.borrow_mut();
            let Some(index) =
                navigations.iter().position(|(known, _)| std::ptr::eq(&**known, navigation))
            else {
                drop(navigations);
                self.push();
                return;
            };
            navigations.remove(index).1
        };
        let visit = self.history.borrow_mut().completed(id, error.is_none());
        let Some(visit) = visit else {
            self.push();
            return;
        };
        if let Some(error) = error {
            let message = protocol::navigation_error(
                &error.domain().to_string(),
                error.code() as i64,
                &error.localizedDescription().to_string(),
            );
            if let Some(message) = message {
                *self.error.borrow_mut() = Some(("navigation-failed".into(), message));
                let domain = error.domain().to_string();
                self.certificate_error
                    .set(protocol::certificate_error(&domain, error.code() as i64));
            }
        }
        if visit {
            self.push_history(true);
        }
        self.push();
    }

    fn observed(&self, key: &str) {
        match key {
            // Fragment, pushState and same-document back/forward have no delegate callbacks.
            "URL"
                if self.navigations.borrow().is_empty() && !unsafe { self.webview.isLoading() } =>
            {
                if self.history.borrow_mut().source_changed(false) {
                    self.push_history(true);
                }
            }
            "title" if self.history.borrow().title_changed() => self.push_history(false),
            _ => {}
        }
        if self.popup && key == "title" {
            let title =
                unsafe { self.webview.title() }.map(|title| title.to_string()).unwrap_or_default();
            self.panel.setTitle(&NSString::from_str(&protocol::wire_title(&title)));
        }
        self.push();
    }

    /// Records a request before WebKit reports the provisional navigation.
    fn navigate(&self, action: impl FnOnce() -> Option<Retained<WKNavigation>>) {
        // Main's own navigation replaces any load still waiting for approval.
        self.cancel_held_gates();
        self.history.borrow_mut().requested();
        match action() {
            // Known up front, so `stop` can drop its late start callback.
            Some(navigation) => {
                self.navigation_id(Some(&navigation));
            }
            None => self.history.borrow_mut().invalidate(),
        }
        self.push();
    }

    fn stop(&self) {
        self.cancel_held_gates();
        self.provisional.set(false);
        self.history.borrow_mut().stop();
        let stopped: Vec<_> =
            self.navigations.borrow_mut().drain(..).map(|(navigation, _)| navigation).collect();
        let mut list = self.stopped.borrow_mut();
        list.extend(stopped);
        let excess = list.len().saturating_sub(16);
        list.drain(..excess);
        drop(list);
        unsafe { self.webview.stopLoading() };
        self.push();
    }

    /// WebKit sends no failure callback for a load its policy handler cancelled, so a
    /// refused main-frame load ends here as a failed navigation on `url`.
    fn refuse(&self, url: &str, message: &str) {
        self.provisional.set(false);
        self.history.borrow_mut().invalidate();
        self.navigations.borrow_mut().clear();
        *self.requested.borrow_mut() = url.to_string();
        *self.error.borrow_mut() = Some(("navigation-failed".into(), message.into()));
        self.certificate_error.set(false);
        self.push();
    }

    fn load(&self, url: &str) -> Option<Retained<WKNavigation>> {
        let request = NSURL::URLWithString(&NSString::from_str(url))
            .map(|url| NSURLRequest::requestWithURL(&url))?;
        *self.requested.borrow_mut() = url.to_string();
        *self.error.borrow_mut() = None;
        self.certificate_error.set(false);
        unsafe { self.webview.loadRequest(&request) }
    }

    /// Site information facts: whether the failed load was a certificate rejection and,
    /// for a committed HTTPS document on `url`'s host, the server certificate WebKit
    /// accepted (WebKit rejects invalid certificates; the helper offers no way past).
    fn site_info(&self, url: Option<&str>) -> serde_json::Value {
        let failed = self.error.borrow().is_some();
        let mut facts = json!({ "certificateError": failed && self.certificate_error.get() });
        let current = url_string(unsafe { self.webview.URL() }.as_deref());
        let host = |value: &str| {
            url::Url::parse(value)
                .ok()
                .filter(|url| url.scheme() == "https")
                .and_then(|url| url.host_str().map(str::to_owned))
        };
        let same_host = url.and_then(host).is_some_and(|wanted| host(&current) == Some(wanted));
        if !failed && same_host {
            #[allow(deprecated)]
            let leaf = unsafe { self.webview.serverTrust() }
                .and_then(|trust| unsafe { trust.certificate_at_index(0) });
            if let Some(certificate) =
                leaf.and_then(|leaf| skiff::certificate::summary(&unsafe { leaf.data() }.to_vec()))
            {
                facts["certificate"] = certificate;
            }
        }
        facts
    }

    fn snapshot(&self) -> serde_json::Value {
        let url = url_string(unsafe { self.webview.URL() }.as_deref());
        let title =
            unsafe { self.webview.title() }.map(|title| title.to_string()).unwrap_or_default();
        let error = self.error.borrow();
        let mut state = json!({
            "viewId": self.id, "engine": "wkwebview",
            "url": if error.is_some() || !protocol::allowed_url(&url, false) { self.requested.borrow().clone() } else { url },
            "title": if error.is_some() { String::new() } else { protocol::wire_title(&title) },
            "canGoBack": unsafe { self.webview.canGoBack() },
            "canGoForward": unsafe { self.webview.canGoForward() },
            "loading": self.history.borrow().loading(),
        });
        if let Some((code, message)) = error.as_ref() {
            state["errorCode"] = json!(code);
            state["error"] = json!(message);
        }
        state
    }

    fn push(&self) {
        if self.closed.get() {
            return;
        }
        let state = self.snapshot();
        if self.pushed.borrow().as_ref() != Some(&state) {
            protocol::emit(json!({ "event": "state", "viewId": self.id, "state": state.clone() }));
            *self.pushed.borrow_mut() = Some(state);
        }
    }

    fn push_history(&self, visit: bool) {
        let url = url_string(unsafe { self.webview.URL() }.as_deref());
        let title =
            unsafe { self.webview.title() }.map(|title| title.to_string()).unwrap_or_default();
        if let Some(message) =
            protocol::history_message(&self.root_id, &self.id, &url, &title, visit)
        {
            protocol::emit(message);
        }
    }

    fn new_tab(&self, url: &str) {
        if protocol::allowed_url(url, false) {
            protocol::emit(json!({ "event": "new-tab", "viewId": self.id, "url": url }));
        }
    }

    fn fail(&self, code: &str, message: &str) {
        // A crashed popup closes like WebView2's; a tab keeps its crash page for recovery.
        if self.popup {
            if let Some(view) = VIEWS.with(|views| views.borrow().get(&self.id).cloned()) {
                discard(&view);
            }
            return;
        }
        self.close_popups();
        self.dismiss_dialogs();
        self.end_find();
        downloads::cancel_view(&self.id);
        self.history.borrow_mut().invalidate();
        self.navigations.borrow_mut().clear();
        *self.error.borrow_mut() = Some((code.to_string(), message.to_string()));
        self.certificate_error.set(false);
        let state = json!({
            "viewId": self.id, "engine": "wkwebview", "url": self.requested.borrow().clone(), "title": "",
            "canGoBack": false, "canGoForward": false, "loading": false, "error": message, "errorCode": code
        });
        protocol::emit(json!({ "event": "state", "viewId": self.id, "state": state.clone() }));
        *self.pushed.borrow_mut() = Some(state);
    }
}

fn reapply_all() {
    let mtm = main_thread();
    let views: Vec<_> = VIEWS.with(|views| views.borrow().values().cloned().collect());
    for view in views {
        view.apply(mtm);
    }
}

/// Space switches, app activation (which can raise the parent above its panel) and
/// display changes all re-place every panel against its parent.
fn observe_window_environment() -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let block = RcBlock::new(|_| DispatchQueue::main().exec_async(reapply_all));
    let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
    let default = NSNotificationCenter::defaultCenter();
    let queue = NSOperationQueue::mainQueue();
    unsafe {
        [
            (&workspace, NSWorkspaceActiveSpaceDidChangeNotification),
            (&workspace, NSWorkspaceDidActivateApplicationNotification),
            (&default, NSApplicationDidChangeScreenParametersNotification),
        ]
        .into_iter()
        .map(|(center, name)| {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&queue),
                &block,
            )
        })
        .collect()
    }
}

fn checked_bounds(command: &Command) -> Result<Option<protocol::Bounds>, &'static str> {
    match command.bounds {
        // Main hides a view by giving it no room, too.
        Some(bounds) if bounds.width <= 0.0 || bounds.height <= 0.0 => Ok(None),
        Some(bounds) if !bounds.valid() => Err("Invalid browser view bounds."),
        bounds => Ok(bounds.map(|bounds| bounds.on_screen())),
    }
}

fn open(command: &Command, mtm: MainThreadMarker) -> Result<(), &'static str> {
    let id = command.view_id.as_deref().filter(|id| protocol::allowed_view_id(id));
    let url = command.url.as_deref().filter(|url| protocol::allowed_url(url, true));
    let (Some(id), Some(url)) = (id, url) else {
        return Err("A browser view id and HTTP(S) URL are required.");
    };
    if VIEWS.with(|views| views.borrow().contains_key(id)) {
        return Err("Browser view already exists.");
    }
    let parent = protocol::parent_window(command)?;
    let bounds = checked_bounds(command)?;
    let store = data_store(mtm)?;
    let zoom = match command.page_zoom_percent {
        Some(percent) if !protocol::allowed_page_zoom(percent) => return Err("Invalid page zoom."),
        percent => percent.unwrap_or(100.0),
    };
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1024.0, 768.0));
    let panel =
        new_panel(rect, NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel, mtm);
    let webview = unsafe {
        let configuration = WKWebViewConfiguration::new(mtm);
        configuration.setWebsiteDataStore(&store);
        track_frames(&configuration, mtm);
        deny_geolocation(&configuration, mtm);
        WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &configuration)
    };
    panel.setHasShadow(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle
            | NSWindowCollectionBehavior::Transient,
    );
    let view = register_view(id, id, panel, webview, url, mtm);
    view.parent_window.set(parent);
    view.placement.set(Placement {
        bounds,
        parent_shown: command.visible.unwrap_or(false),
        ..Placement::default()
    });
    view.tab_shortcuts.set(command.tab_shortcuts == Some(true));
    view.navigation_gate.set(command.navigation_gate == Some(true));
    unsafe { view.webview.setPageZoom(zoom / 100.0) };
    view.apply(mtm);
    view.navigate(|| view.load(url));
    Ok(())
}

/// Wires a new web view to its delegate and registers it. A popup's id differs from
/// its root's; a tab is its own root.
fn register_view(
    id: &str,
    root_id: &str,
    panel: Retained<BrowserPanel>,
    webview: Retained<WKWebView>,
    url: &str,
    mtm: MainThreadMarker,
) -> Rc<View> {
    unsafe { webview.setAllowsBackForwardNavigationGestures(true) };
    webview.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    // The page sits in a container so bars can take the top of the window.
    let container = NSView::initWithFrame(NSView::alloc(mtm), webview.frame());
    panel.setContentView(Some(&container));
    container.addSubview(&webview);
    webview.setFrame(container.bounds());
    let delegate = NavigationDelegate::new(id, mtm);
    let view = Rc::new(View {
        id: id.to_string(),
        root_id: root_id.to_string(),
        popup: id != root_id,
        panel,
        webview,
        container,
        find_bar: RefCell::new(None),
        delegate,
        parent_window: Cell::new(None),
        placement: Cell::new(Placement::default()),
        mode: Cell::new(PanelMode::Hidden),
        closed: Cell::new(false),
        history: RefCell::new(HistoryNavigation::default()),
        navigations: RefCell::new(Vec::new()),
        stopped: RefCell::new(Vec::new()),
        next_navigation: Cell::new(0),
        requested: RefCell::new(url.to_string()),
        error: RefCell::new(None),
        certificate_error: Cell::new(false),
        pushed: RefCell::new(None),
        tab_shortcuts: Cell::new(false),
        tab_modifier_held: Cell::new(false),
        mouse_pressed: Cell::new(false),
        provisional: Cell::new(false),
        policy_url: RefCell::new(String::new()),
        committed_url: RefCell::new(String::new()),
        navigation_gate: Cell::new(false),
        gate_approvals: RefCell::new(protocol::NavigationApprovals::default()),
        held_gates: RefCell::new(Vec::new()),
        frames: RefCell::new(FrameTracker::default()),
        control_turn: RefCell::new(None),
        control_bar: RefCell::new(None),
        dialogs: RefCell::new(Vec::new()),
    });
    let _ = view.panel.ivars().view_id.set(id.to_string());
    VIEWS.with(|views| views.borrow_mut().insert(id.to_string(), view.clone()));
    unsafe {
        view.webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*view.delegate)));
        view.webview.setUIDelegate(Some(ProtocolObject::from_ref(&*view.delegate)));
        for key in OBSERVED_KEYS {
            view.webview.addObserver_forKeyPath_options_context(
                &view.delegate,
                &NSString::from_str(key),
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
    }
    view
}

/// Removes a view the helper closes on its own (popup close, crash, root close).
fn discard(view: &Rc<View>) {
    VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        if views.get(&view.id).is_some_and(|current| Rc::ptr_eq(current, view)) {
            views.remove(&view.id);
        }
    });
    view.close();
}

fn view_command(
    view: &View,
    command: &Command,
    mtm: MainThreadMarker,
) -> Result<Option<serde_json::Value>, &'static str> {
    match command.op.as_str() {
        "bounds" => {
            let bounds = checked_bounds(command)?;
            view.placement.set(Placement { bounds, ..view.placement.get() });
        }
        "parent" => {
            let visible = command.visible.ok_or("Parent visibility is required.")?;
            if let Some(parent) = protocol::parent_window(command)? {
                view.parent_window.set(Some(parent));
            }
            view.placement.set(Placement { parent_shown: visible, ..view.placement.get() });
        }
        // The parent is the app that started the helper, and takes the keyboard back.
        "focus-host" => {
            let parent = NSRunningApplication::runningApplicationWithProcessIdentifier(
                std::os::unix::process::parent_id() as i32,
            );
            if let Some(parent) = parent {
                NSApplication::sharedApplication(mtm).yieldActivationToApplication(&parent);
                parent.activateWithOptions(NSApplicationActivationOptions::empty());
            }
            return Ok(None);
        }
        "background" => {
            let enabled = command.enabled.ok_or("Background state is required.")?;
            view.placement.set(Placement { background: enabled, ..view.placement.get() });
        }
        "control-activity" => {
            view.control_activity(command.turn_id.clone(), mtm)?;
            return Ok(None);
        }
        "focus" => {
            view.apply(mtm);
            if !view.popup && !matches!(view.mode.get(), PanelMode::Shown(_)) {
                return Err("Browser view is not visible.");
            }
            // Explicit focus is the only path that activates the helper and makes the
            // panel key; background work never calls it.
            view.panel.ivars().key_allowed.set(true);
            NSApplication::sharedApplication(mtm).activate();
            view.panel.makeKeyAndOrderFront(None);
            view.panel.makeFirstResponder(Some(&view.webview));
            view.restore_frame_focus();
            return Ok(None);
        }
        "focus-emulation" => {
            let enabled = command.enabled.ok_or("Focus emulation state is required.")?;
            view.set_focus_emulation(enabled);
            return Ok(None);
        }
        "navigation-gate" => {
            let enabled = command.navigation_gate.ok_or("Navigation gate state is required.")?;
            view.set_navigation_gate(enabled);
            return Ok(None);
        }
        "navigation-decision" => {
            let (Some(id), Some(allow)) = (command.gate_id, command.allow) else {
                return Err("A gate id and decision are required.");
            };
            view.decide_gate(id, allow);
            return Ok(None);
        }
        "tab-shortcuts" => {
            let enabled = command.tab_shortcuts.ok_or("Tab shortcut state is required.")?;
            view.set_tab_shortcuts(enabled);
            return Ok(None);
        }
        "view-state" => {
            view.apply(mtm);
            let mut state = view.state(mtm);
            state["page"] = view.snapshot();
            return Ok(Some(state));
        }
        "navigate" => {
            let url = command
                .url
                .as_deref()
                .filter(|url| protocol::allowed_url(url, false))
                .ok_or("An HTTP(S) URL is required.")?;
            if command.approved == Some(true) && view.navigation_gate.get() {
                view.gate_approvals.borrow_mut().allow(url)?;
            }
            view.navigate(|| view.load(url));
            return Ok(None);
        }
        "nav" => {
            let webview = &view.webview;
            match command.action.as_deref() {
                Some("back") if unsafe { webview.canGoBack() } => {
                    view.navigate(|| unsafe { webview.goBack() })
                }
                Some("forward") if unsafe { webview.canGoForward() } => {
                    view.navigate(|| unsafe { webview.goForward() })
                }
                Some("back" | "forward") => {}
                Some("stop") => view.stop(),
                Some("reload") => {
                    // A failed or crashed document reloads the URL main last asked for.
                    if view.error.borrow().is_some() {
                        let url = view.requested.borrow().clone();
                        view.navigate(|| view.load(&url));
                    } else {
                        view.navigate(|| unsafe { webview.reload() });
                    }
                }
                _ => return Err("Unsupported navigation action."),
            }
            return Ok(None);
        }
        "evaluate" => {
            let expression = command.expression.as_deref().ok_or("An expression is required.")?;
            let world = content_world(command.world.as_deref(), mtm)?;
            let frame = match command.frame.as_deref() {
                None | Some(frames::MAIN_FRAME) => None,
                Some(id) => {
                    Some(view.frames.borrow().info(id).ok_or("No frame for given id found.")?)
                }
            };
            let program = evaluation::Evaluation {
                expression,
                guard: command.guard.as_deref(),
                then: command.then.as_deref(),
            };
            evaluate(view, command.id, program, frame.as_deref(), &world);
            return Err(DEFERRED);
        }
        "frames" => return Ok(Some(json!({ "frames": view.frames.borrow().snapshot() }))),
        "input" => {
            let input = command.input.as_ref().ok_or("Input is required.")?;
            view.input(input, mtm)?;
            return Ok(None);
        }
        "print" => {
            view.print()?;
            return Ok(None);
        }
        "site-info" => return Ok(Some(view.site_info(command.url.as_deref()))),
        "screenshot" => {
            screenshot(view, command, mtm)?;
            return Err(DEFERRED);
        }
        "capture-annotation" => {
            capture_annotation(view, command.id, mtm)?;
            return Err(DEFERRED);
        }
        "page-zoom" => {
            let percent = command
                .page_zoom_percent
                .filter(|percent| protocol::allowed_page_zoom(*percent))
                .ok_or("Invalid page zoom.")?;
            unsafe { view.webview.setPageZoom(percent / 100.0) };
            return Ok(None);
        }
        // Device pixels per CSS pixel. WebKit before macOS 26 leaves page zoom out of the
        // page's devicePixelRatio, so crops and screenshot budgets use this instead.
        "pixel-ratio" => {
            let zoom = unsafe { view.webview.pageZoom() };
            return Ok(Some(json!({ "value": view.panel.backingScaleFactor() * zoom })));
        }
        _ => return Err("Unsupported WKWebView command."),
    }
    view.apply(mtm);
    Ok(None)
}

/// `view_command` error meaning the reply is sent later by a completion handler.
const DEFERRED: &str = "";

fn dispatch(command: Command) {
    if protocol::output_failed() {
        std::process::exit(1);
    }
    match command.op.as_str() {
        "quit" => exit_after_cookie_flush(Some(command.id)),
        "open" => match open(&command, main_thread()) {
            Ok(()) => protocol::success(command.id),
            Err(message) => protocol::failure(command.id, "invalid", message),
        },
        // Approved downloads outlive their view; the owner id still has to match.
        "download-decide" | "download-action" => match downloads::command(&command) {
            Ok(()) => protocol::success(command.id),
            Err(message) => protocol::failure(command.id, "invalid", message),
        },
        "import-profile-cookies" | "cookie-count" | "site-cookies" | "clear" => {
            if let Err(message) = profile_command(&command, main_thread()) {
                protocol::failure(command.id, "invalid", message);
            }
        }
        "close" => {
            let id = command.view_id.as_deref().unwrap_or_default();
            if let Some(view) = VIEWS.with(|views| views.borrow_mut().remove(id)) {
                view.close();
            }
            protocol::success(command.id);
        }
        _ => {
            let id = command.view_id.as_deref().unwrap_or_default();
            let Some(view) = VIEWS.with(|views| views.borrow().get(id).cloned()) else {
                protocol::failure(command.id, "not-found", "Browser view not found.");
                return;
            };
            match view_command(&view, &command, main_thread()) {
                Ok(result) => protocol::reply(command.id, result),
                Err(DEFERRED) => {}
                Err(message) => protocol::failure(command.id, "invalid", message),
            }
        }
    }
}
