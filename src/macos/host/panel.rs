//! The window a view lives in.
use super::*;

#[derive(Default)]
pub(super) struct PanelIvars {
    /// Set by an explicit `focus` or a real user click; cleared when the panel loses key
    /// status or leaves the screen, so ordering a panel in never takes keyboard focus.
    pub(super) key_allowed: Cell<bool>,
    /// Background control: WebKit sees the panel as key (page focus, `document.hasFocus()`)
    /// while AppKit never makes it key, so it takes no keyboard focus from the user.
    pub(super) focus_emulated: Cell<bool>,
    pub(super) view_id: OnceCell<String>,
}

define_class!(
    /// Borderless panels refuse key status by default; the browser needs it for typing
    /// after an explicit focus. It never becomes main, so it never activates the helper.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SkiffBrowserPanel"]
    #[ivars = PanelIvars]
    pub(super) struct BrowserPanel;

    impl BrowserPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().key_allowed.get()
        }

        #[unsafe(method(isKeyWindow))]
        fn is_key_window(&self) -> bool {
            self.ivars().focus_emulated.get() || unsafe { msg_send![super(self), isKeyWindow] }
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        // Cmd chords reach the window before the web view; unmatched ones go to the page.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // WebKit hands a key the page ignored back to the app. A synthesized one stops
            // here, or an agent's Cmd+V would run again through the Edit menu.
            synthesized_key(event) || self.key_event(event) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(printPage:))]
        fn print_page(&self, _item: &NSMenuItem) {
            if let Some(view) = self.view() {
                let _ = view.print();
            }
        }

        /// The print sheet leaves the app inactive, without a window that has the keyboard.
        /// The page had it before and takes it back once the sheet is gone.
        #[unsafe(method(printOperationDidRun:success:contextInfo:))]
        fn did_print(&self, _print: &AnyObject, _success: Bool, _context: *mut std::ffi::c_void) {
            let Some(id) = self.ivars().view_id.get().cloned() else { return };
            DispatchQueue::main().exec_async(move || {
                let view = VIEWS.with(|views| views.borrow().get(&id).cloned());
                if let Some(view) = view.filter(|view| view.panel.isVisible()) {
                    // The sheet took the keyboard, which withdrew the permission `focus` gave.
                    view.panel.ivars().key_allowed.set(true);
                    NSApplication::sharedApplication(main_thread()).activate();
                    view.panel.makeKeyAndOrderFront(None);
                }
            });
        }

        /// The Find items of the Edit menu; the item's tag is the action.
        #[unsafe(method(findInPage:))]
        fn find_in_page(&self, item: &NSMenuItem) {
            if let Some(view) = self.view() {
                view.find(find::FindAction::from_tag(item.tag()));
            }
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if self.key_event(event) {
                return;
            }
            if matches!(
                event.r#type(),
                NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
            ) {
                self.ivars().key_allowed.set(true);
            }
            if synthesized_key(event) {
                return;
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            self.ivars().key_allowed.set(false);
            unsafe { msg_send![super(self), resignKeyWindow] }
        }
    }
);

impl BrowserPanel {
    /// AppKit key status, ignoring focus emulation.
    pub(super) fn really_key(&self) -> bool {
        unsafe { msg_send![super(self), isKeyWindow] }
    }

    pub(super) fn view(&self) -> Option<Rc<View>> {
        let id = self.ivars().view_id.get()?;
        VIEWS.with(|views| views.borrow().get(id).cloned())
    }

    pub(super) fn key_event(&self, event: &NSEvent) -> bool {
        self.view().is_some_and(|view| view.key_event(event))
    }
}

pub(super) fn new_panel(
    rect: NSRect,
    style: NSWindowStyleMask,
    mtm: MainThreadMarker,
) -> Retained<BrowserPanel> {
    let panel: Retained<BrowserPanel> = unsafe {
        msg_send![
            super(BrowserPanel::alloc(mtm).set_ivars(PanelIvars::default())),
            initWithContentRect: rect,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };
    unsafe { panel.setReleasedWhenClosed(false) };
    // Panels hide when their app deactivates; this helper is never the active app.
    panel.setHidesOnDeactivate(false);
    panel
}
