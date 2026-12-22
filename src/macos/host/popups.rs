//! Windows a page opens, and the bar that shows one is being controlled.
use super::*;

/// Hosts a page-opened window in a titled window built from WebKit's configuration, so
/// `window.opener` and the shared session keep working. WebKit loads the request itself.
pub(super) fn open_popup(
    opener: &View,
    configuration: &WKWebViewConfiguration,
    url: &str,
    size: (Option<f64>, Option<f64>),
    position: (Option<f64>, Option<f64>),
    mtm: MainThreadMarker,
) -> Option<Retained<WKWebView>> {
    if opener.error.borrow().as_ref().is_some_and(|(code, _)| code == "runtime-crashed") {
        return None;
    }
    let root = VIEWS.with(|views| views.borrow().get(&opener.root_id).cloned())?;
    if root.closed.get() {
        return None;
    }
    let number = NEXT_POPUP.with(|next| {
        next.set(next.get() + 1);
        next.get()
    });
    let id = format!("{}:popup:{number}", root.id);
    let primary = primary_height(mtm);
    let anchor = if opener.popup || matches!(opener.mode.get(), PanelMode::Shown(_)) {
        opener.panel.frame()
    } else {
        NSScreen::mainScreen(mtm).map_or(opener.panel.frame(), |screen| screen.visibleFrame())
    };
    let bounds =
        overlay::popup_bounds(size, position, &overlay::from_appkit(&frame_of(anchor), primary));
    let content = ns_rect(overlay::to_appkit(&bounds, primary));
    let panel = new_panel(
        content,
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable,
        mtm,
    );
    let webview = unsafe {
        WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), content, configuration)
    };
    let url = if protocol::allowed_url(url, false) { url } else { "about:blank" };
    let view = register_view(&id, &root.id, panel, webview, url, mtm);
    // WebKit loads the popup's first document right away; it is gated like its root.
    view.navigation_gate.set(root.navigation_gate.get());
    view.panel.setDelegate(Some(ProtocolObject::from_ref(&*view.delegate)));
    // The initial document is pending until WebKit starts loading it.
    view.history.borrow_mut().requested();
    protocol::emit(json!({ "event": "popup-opened", "viewId": id, "rootId": root.id, "url": url }));
    // A popup the user opened from a focused tab takes focus; one opened by background
    // work only appears, so it never steals the keyboard.
    if opener.panel.really_key() {
        view.panel.ivars().key_allowed.set(true);
        NSApplication::sharedApplication(mtm).activate();
        view.panel.makeKeyAndOrderFront(None);
        view.panel.makeFirstResponder(Some(&view.webview));
        protocol::emit(json!({ "event": "control-focused", "viewId": id }));
    } else {
        view.panel.orderFrontRegardless();
    }
    view.push();
    Some(view.webview.clone())
}

impl View {
    /// Shows or hides the popup's native "AI controlling" bar and Stop button above the
    /// page, like WebView2's popup chrome. Tabs show control activity in main's own UI.
    pub(super) fn control_activity(
        &self,
        turn: Option<String>,
        mtm: MainThreadMarker,
    ) -> Result<(), &'static str> {
        if !self.popup {
            return Err("Control activity is shown only in popup windows.");
        }
        if !protocol::allowed_control_turn(turn.as_deref()) {
            return Err("Invalid control turn.");
        }
        if turn.is_some() && self.control_bar.borrow().is_none() {
            let bar = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            bar.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewMinYMargin,
            );
            let label = NSTextField::labelWithString(&NSString::from_str("AI controlling"), mtm);
            label.setFrame(NSRect::new(NSPoint::new(12.0, 11.0), NSSize::new(180.0, 18.0)));
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str("Stop"),
                    Some(&self.delegate),
                    Some(sel!(controlStop:)),
                    mtm,
                )
            };
            button.setFrame(NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(72.0, 28.0)));
            button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            bar.addSubview(&label);
            bar.addSubview(&button);
            self.container.addSubview(&bar);
            *self.control_bar.borrow_mut() = Some(bar);
        }
        *self.control_turn.borrow_mut() = turn;
        self.layout();
        Ok(())
    }

    pub(super) fn control_stop(&self) {
        if let Some(turn) = self.control_turn.borrow().as_ref() {
            protocol::emit(json!({ "event": "control-stop", "viewId": self.id, "turnId": turn }));
        }
    }

    pub(super) fn close_popups(&self) {
        let popups: Vec<_> = VIEWS.with(|views| {
            let views = views.borrow();
            views.values().filter(|view| view.popup && view.root_id == self.id).cloned().collect()
        });
        for popup in popups {
            discard(&popup);
        }
    }
}
