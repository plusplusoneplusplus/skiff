//! Find in page: a bar above the page that drives WebKit's own search.
use super::{View, VIEWS};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSControl, NSControlTextEditingDelegate,
    NSEventModifierFlags, NSResponder, NSSearchField, NSSearchFieldDelegate, NSTextField,
    NSTextFieldDelegate, NSTextView, NSView,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};
use objc2_web_kit::{WKFindConfiguration, WKFindResult};
use std::ptr::NonNull;

pub(super) const FIND_BAR_HEIGHT: f64 = 36.0;

/// Searching starts at the selection, so without this each typed letter would move on to
/// the next match instead of refining the current one.
const SEARCH_FROM_MATCH: &str = "getSelection().rangeCount && getSelection().collapseToStart()";

pub(super) struct FindBarIvars {
    view_id: String,
    field: Retained<NSSearchField>,
    missing: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SkiffFindBar"]
    #[ivars = FindBarIvars]
    pub(super) struct FindBar;

    impl FindBar {
        #[unsafe(method(findNext:))]
        fn find_next(&self, _sender: &NSObject) {
            self.with_view(|view| view.find(FindAction::Next));
        }

        #[unsafe(method(findPrevious:))]
        fn find_previous(&self, _sender: &NSObject) {
            self.with_view(|view| view.find(FindAction::Previous));
        }

        #[unsafe(method(closeFind:))]
        fn close_find(&self, _sender: &NSObject) {
            self.with_view(View::end_find);
        }
    }

    unsafe impl NSObjectProtocol for FindBar {}

    unsafe impl NSControlTextEditingDelegate for FindBar {
        #[unsafe(method(controlTextDidChange:))]
        fn text_changed(&self, _notification: &NSNotification) {
            self.with_view(|view| view.find(FindAction::Refine));
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn command(&self, _control: &NSControl, _text: &NSTextView, command: Sel) -> bool {
            self.field_command(command)
        }
    }

    unsafe impl NSTextFieldDelegate for FindBar {}
    unsafe impl NSSearchFieldDelegate for FindBar {}
);

impl FindBar {
    fn new(view_id: &str, width: f64, mtm: MainThreadMarker) -> Retained<Self> {
        let field = NSSearchField::new(mtm);
        field.setPlaceholderString(Some(&NSString::from_str("Find in page")));
        let missing = NSTextField::labelWithString(&NSString::from_str("Not found"), mtm);
        missing.setHidden(true);
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(width, FIND_BAR_HEIGHT));
        let this = Self::alloc(mtm).set_ivars(FindBarIvars {
            view_id: view_id.to_string(),
            field: field.clone(),
            missing: missing.clone(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*this))) };
        // Laid out from the right edge: Not found, previous, next, Done.
        let place = |view: &NSView, right: f64, y: f64, size: NSSize| {
            view.setFrame(NSRect::new(NSPoint::new(width - right, y), size));
            view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            this.addSubview(view);
        };
        place(&missing, 236.0, 9.0, NSSize::new(72.0, 18.0));
        for (title, label, action, right, button_width) in [
            ("‹", "Find previous", sel!(findPrevious:), 160.0, 36.0),
            ("›", "Find next", sel!(findNext:), 122.0, 36.0),
            ("Done", "Close find", sel!(closeFind:), 80.0, 68.0),
        ] {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(&this),
                    Some(action),
                    mtm,
                )
            };
            button.setToolTip(Some(&NSString::from_str(label)));
            place(&button, right, 4.0, NSSize::new(button_width, 28.0));
        }
        field.setFrame(NSRect::new(
            NSPoint::new(12.0, 6.0),
            NSSize::new((width - 256.0).max(60.0), 24.0),
        ));
        field.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        this.addSubview(&field);
        this
    }

    /// Enter, Shift+Enter and Escape; other keys keep editing the text.
    fn field_command(&self, command: Sel) -> bool {
        if command == sel!(insertNewline:) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let shift = event
                .is_some_and(|event| event.modifierFlags().contains(NSEventModifierFlags::Shift));
            let action = if shift { FindAction::Previous } else { FindAction::Next };
            self.with_view(|view| view.find(action));
            return true;
        }
        if command == sel!(cancelOperation:) {
            self.with_view(View::end_find);
            return true;
        }
        false
    }

    fn with_view(&self, act: impl FnOnce(&View)) {
        let view = VIEWS.with(|views| views.borrow().get(&self.ivars().view_id).cloned());
        if let Some(view) = view {
            act(&view);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum FindAction {
    /// Show the bar, ready to type.
    Show,
    Next,
    Previous,
    /// The text changed: keep the current match if it still fits.
    Refine,
}

impl FindAction {
    /// The tag of the action's Edit menu item.
    pub(super) fn from_tag(tag: isize) -> Self {
        match tag {
            2 => Self::Next,
            3 => Self::Previous,
            _ => Self::Show,
        }
    }
}

impl View {
    pub(super) fn find(&self, action: FindAction) {
        if self.closed.get() || self.error.borrow().is_some() {
            return;
        }
        let shown = self.find_bar.borrow().clone();
        let bar = shown.clone().unwrap_or_else(|| {
            let width = self.container.bounds().size.width;
            let bar = FindBar::new(&self.id, width, self.panel.mtm());
            self.container.addSubview(&bar);
            *self.find_bar.borrow_mut() = Some(bar.clone());
            self.layout();
            bar
        });
        if shown.is_none() || action == FindAction::Show {
            self.panel.makeFirstResponder(Some(&bar.ivars().field));
            return;
        }
        let text = bar.ivars().field.stringValue();
        if text.is_empty() {
            bar.ivars().missing.setHidden(true);
            return;
        }
        let configuration = unsafe { WKFindConfiguration::new(self.panel.mtm()) };
        unsafe { configuration.setBackwards(action == FindAction::Previous) };
        let missing = bar.ivars().missing.clone();
        let found = RcBlock::new(move |result: NonNull<WKFindResult>| {
            missing.setHidden(unsafe { result.as_ref().matchFound() });
        });
        unsafe {
            if action == FindAction::Refine {
                self.webview.evaluateJavaScript_completionHandler(
                    &NSString::from_str(SEARCH_FROM_MATCH),
                    None,
                );
            }
            self.webview.findString_withConfiguration_completionHandler(
                &text,
                Some(&configuration),
                &found,
            );
        }
    }

    /// Closes the find bar and gives the keyboard back to the page.
    pub(super) fn end_find(&self) {
        let Some(bar) = self.find_bar.borrow_mut().take() else { return };
        let typing = self.focus_within(&bar);
        bar.removeFromSuperview();
        self.layout();
        if typing {
            self.panel.makeFirstResponder(Some(&self.webview));
        }
    }
}
