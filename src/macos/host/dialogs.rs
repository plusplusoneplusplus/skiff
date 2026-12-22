//! Page dialogs, the upload picker and HTTP sign-in, as sheets on the page's own window.
//!
//! WebKit waits for one answer per request and aborts the helper if a handler is dropped
//! unanswered, so every sheet is answered exactly once: by the user, or with "cancel" when
//! its view closes or crashes. A view nobody is looking at, or one an agent is driving,
//! cannot answer; it gets WebKit's own default right away.
use super::{NavigationDelegate, View, VIEWS};
use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{sel, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem,
    NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSPrintInfo,
    NSSecureTextField, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{
    NSArray, NSPoint, NSRect, NSSize, NSString, NSURLAuthenticationChallenge,
    NSURLAuthenticationMethodDefault, NSURLAuthenticationMethodHTTPBasic,
    NSURLAuthenticationMethodHTTPDigest, NSURLAuthenticationMethodNTLM, NSURLCredential,
    NSURLCredentialPersistence, NSURLSessionAuthChallengeDisposition, NSURL,
};
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKOpenPanelParameters, WKPermissionDecision, WKSecurityOrigin,
};
use std::cell::RefCell;
use std::rc::Rc;

/// Reads a property of a challenge or its protection space. WebKit hands out stand-ins that
/// forward to the real object, which objc2's debug checks refuse as "method not found".
unsafe fn forwarded<R>(object: &AnyObject, property: Sel) -> R {
    let send: unsafe extern "C-unwind" fn(&AnyObject, Sel) -> R =
        std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn());
    send(object, property)
}

unsafe fn forwarded_object<T: Message>(object: &AnyObject, property: Sel) -> Option<Retained<T>> {
    Retained::retain(forwarded::<*mut T>(object, property))
}

/// Answers WebKit once; true means the user accepted.
type Answer = Rc<RefCell<Option<Box<dyn FnOnce(bool)>>>>;

pub(super) struct Dialog {
    sheet: Retained<NSWindow>,
    answer: Answer,
}

fn take(answer: &Answer) -> Option<Box<dyn FnOnce(bool)>> {
    answer.borrow_mut().take()
}

impl View {
    /// A user can see this view and is the one using it.
    fn can_ask(&self) -> bool {
        !self.closed.get()
            && self.panel.isVisible()
            && self.panel.alphaValue() > 0.0
            && !self.navigation_gate.get()
    }

    fn present(
        &self,
        sheet: Retained<NSWindow>,
        begin: impl FnOnce(&NSWindow, &RcBlock<dyn Fn(NSModalResponse)>),
        answer: impl FnOnce(bool) + 'static,
    ) {
        let answer: Answer = Rc::new(RefCell::new(Some(Box::new(answer))));
        self.dialogs.borrow_mut().push(Dialog { sheet, answer: answer.clone() });
        let id = self.id.clone();
        let done = RcBlock::new(move |response: NSModalResponse| {
            if let Some(view) = VIEWS.with(|views| views.borrow().get(&id).cloned()) {
                view.dialogs.borrow_mut().retain(|dialog| !Rc::ptr_eq(&dialog.answer, &answer));
            }
            if let Some(answer) = take(&answer) {
                answer(response == NSAlertFirstButtonReturn || response == NSModalResponseOK);
            }
        });
        begin(&self.panel, &done);
    }

    fn present_alert(&self, alert: &NSAlert, answer: impl FnOnce(bool) + 'static) {
        let window = alert.window();
        self.present(
            window,
            |parent, done| alert.beginSheetModalForWindow_completionHandler(parent, Some(done)),
            answer,
        );
    }

    /// The system's print sheet, for `window.print()`, Cmd+P and the `print` command.
    pub(super) fn print(&self) -> Result<(), &'static str> {
        if !self.can_ask() {
            return Err("Browser view is not visible.");
        }
        let typing = self.panel.really_key();
        let panel: &AnyObject = &self.panel;
        unsafe {
            let print = self.webview.printOperationWithPrintInfo(&NSPrintInfo::sharedPrintInfo());
            // The printing view starts out empty-sized, which prints blank pages.
            if let Some(view) = print.view() {
                view.setFrame(self.webview.bounds());
            }
            print.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                &self.panel,
                typing.then_some(panel),
                typing.then_some(sel!(printOperationDidRun:success:contextInfo:)),
                std::ptr::null_mut(),
            );
        }
        Ok(())
    }

    /// Cancels every open sheet; its page is going away.
    pub(super) fn dismiss_dialogs(&self) {
        let dialogs = std::mem::take(&mut *self.dialogs.borrow_mut());
        for dialog in dialogs {
            if let Some(answer) = take(&dialog.answer) {
                answer(false);
            }
            self.panel.endSheet_returnCode(&dialog.sheet, NSModalResponseCancel);
        }
        // What is left is the print sheet.
        if let Some(sheet) = self.panel.attachedSheet() {
            self.panel.endSheet_returnCode(&sheet, NSModalResponseCancel);
        }
    }
}

/// An alert titled with the site that asked, so a page cannot pose as the app.
fn page_alert(
    frame: &WKFrameInfo,
    message: &NSString,
    cancel: bool,
    mtm: MainThreadMarker,
) -> Retained<NSAlert> {
    let origin = unsafe { frame.securityOrigin() };
    let (host, port) = unsafe { (origin.host().to_string(), origin.port()) };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&crate::macos::protocol::dialog_title(&host, port)));
    let message = message.to_string().chars().take(4096).collect::<String>();
    alert.setInformativeText(&NSString::from_str(&message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    if cancel {
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    }
    alert
}

fn field_frame(row: f64) -> NSRect {
    NSRect::new(NSPoint::new(0.0, row * 32.0), NSSize::new(260.0, 24.0))
}

impl NavigationDelegate {
    fn asking_view(&self) -> Option<Rc<View>> {
        self.view().filter(|view| view.can_ask())
    }

    pub(super) fn page_message(
        &self,
        message: &NSString,
        frame: &WKFrameInfo,
        handler: &DynBlock<dyn Fn()>,
    ) {
        let Some(view) = self.asking_view() else { return handler.call(()) };
        let handler = handler.copy();
        view.present_alert(&page_alert(frame, message, false, self.mtm()), move |_| {
            handler.call(())
        });
    }

    pub(super) fn page_confirm(
        &self,
        message: &NSString,
        frame: &WKFrameInfo,
        handler: &DynBlock<dyn Fn(Bool)>,
    ) {
        let Some(view) = self.asking_view() else { return handler.call((Bool::NO,)) };
        let handler = handler.copy();
        view.present_alert(&page_alert(frame, message, true, self.mtm()), move |accepted| {
            handler.call((Bool::new(accepted),))
        });
    }

    pub(super) fn page_prompt(
        &self,
        prompt: &NSString,
        default: Option<&NSString>,
        frame: &WKFrameInfo,
        handler: &DynBlock<dyn Fn(*mut NSString)>,
    ) {
        let Some(view) = self.asking_view() else { return handler.call((std::ptr::null_mut(),)) };
        let alert = page_alert(frame, prompt, true, self.mtm());
        let field = NSTextField::textFieldWithString(
            default.unwrap_or(&NSString::from_str("")),
            self.mtm(),
        );
        field.setFrame(field_frame(0.0));
        alert.setAccessoryView(Some(&field));
        alert.window().setInitialFirstResponder(Some(&field));
        let handler = handler.copy();
        view.present_alert(&alert, move |accepted| {
            let value = field.stringValue();
            let value =
                if accepted { Retained::as_ptr(&value).cast_mut() } else { std::ptr::null_mut() };
            handler.call((value,))
        });
    }

    pub(super) fn page_upload(
        &self,
        parameters: &WKOpenPanelParameters,
        handler: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
    ) {
        let Some(view) = self.asking_view() else { return handler.call((std::ptr::null_mut(),)) };
        let picker = NSOpenPanel::openPanel(self.mtm());
        let folders = unsafe { parameters.allowsDirectories() };
        picker.setAllowsMultipleSelection(unsafe { parameters.allowsMultipleSelection() });
        picker.setCanChooseDirectories(folders);
        picker.setCanChooseFiles(!folders);
        let sheet: Retained<NSWindow> = {
            let window: &NSWindow = &picker;
            window.retain()
        };
        let handler = handler.copy();
        let chosen = picker.clone();
        view.present(
            sheet,
            |parent, done| picker.beginSheetModalForWindow_completionHandler(parent, done),
            move |accepted| {
                let urls = accepted.then(|| chosen.URLs());
                let urls = urls
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |urls| Retained::as_ptr(urls).cast_mut());
                handler.call((urls,))
            },
        );
    }

    /// Camera and microphone. macOS asks once more for the app itself, the first time.
    pub(super) fn page_capture(
        &self,
        origin: &WKSecurityOrigin,
        kind: WKMediaCaptureType,
        handler: &DynBlock<dyn Fn(WKPermissionDecision)>,
    ) {
        let Some(view) = self.asking_view() else {
            return handler.call((WKPermissionDecision::Deny,));
        };
        let both = kind == WKMediaCaptureType::CameraAndMicrophone;
        let site = unsafe { origin.host() }.to_string();
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(&crate::macos::protocol::capture_question(
            &site,
            both || kind == WKMediaCaptureType::Camera,
            both || kind == WKMediaCaptureType::Microphone,
        )));
        alert.addButtonWithTitle(&NSString::from_str("Allow"));
        // Return must not grant a camera to a page that asks while the user types.
        alert.buttons().objectAtIndex(0).setKeyEquivalent(&NSString::from_str(""));
        let refuse = alert.addButtonWithTitle(&NSString::from_str("Don’t Allow"));
        refuse.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        let handler = handler.copy();
        view.present_alert(&alert, move |accepted| {
            handler.call((if accepted {
                WKPermissionDecision::Grant
            } else {
                WKPermissionDecision::Deny
            },))
        });
    }

    /// HTTP sign-in (Basic, Digest, NTLM). Certificates and the rest keep WebKit's handling.
    pub(super) fn page_sign_in(
        &self,
        challenge: &NSURLAuthenticationChallenge,
        handler: &DynBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
    ) {
        let default = || {
            handler.call((
                NSURLSessionAuthChallengeDisposition::PerformDefaultHandling,
                std::ptr::null_mut(),
            ))
        };
        let (Some(space), failures) = (unsafe {
            (
                forwarded_object::<AnyObject>(challenge, sel!(protectionSpace)),
                forwarded::<isize>(challenge, sel!(previousFailureCount)),
            )
        }) else {
            return default();
        };
        let (method, host, private) = unsafe {
            (
                forwarded_object::<NSString>(&space, sel!(authenticationMethod)),
                forwarded_object::<NSString>(&space, sel!(host)),
                forwarded::<Bool>(&space, sel!(receivesCredentialSecurely)).as_bool(),
            )
        };
        let password = unsafe {
            [
                NSURLAuthenticationMethodDefault,
                NSURLAuthenticationMethodHTTPBasic,
                NSURLAuthenticationMethodHTTPDigest,
                NSURLAuthenticationMethodNTLM,
            ]
        }
        .iter()
        .any(|known| method.as_ref().is_some_and(|method| **known == **method));
        let Some(view) = self.asking_view().filter(|_| password) else { return default() };
        let alert = NSAlert::new(self.mtm());
        let host = host.map(|host| host.to_string()).unwrap_or_default();
        alert.setMessageText(&NSString::from_str(&format!("Sign in to {host}")));
        let mut detail = String::new();
        if failures > 0 {
            detail.push_str("That user name or password was not accepted. ");
        }
        if !private {
            detail.push_str("Your password will be sent without encryption.");
        }
        alert.setInformativeText(&NSString::from_str(detail.trim()));
        alert.addButtonWithTitle(&NSString::from_str("Sign In"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        let user = NSTextField::textFieldWithString(&NSString::from_str(""), self.mtm());
        user.setPlaceholderString(Some(&NSString::from_str("User name")));
        user.setFrame(field_frame(1.0));
        let secret = NSSecureTextField::initWithFrame(self.mtm().alloc(), field_frame(0.0));
        secret.setPlaceholderString(Some(&NSString::from_str("Password")));
        let fields = NSView::initWithFrame(
            NSView::alloc(self.mtm()),
            NSRect::new(NSPoint::ZERO, NSSize::new(260.0, 56.0)),
        );
        fields.addSubview(&user);
        fields.addSubview(&secret);
        unsafe { user.setNextKeyView(Some(&secret)) };
        alert.setAccessoryView(Some(&fields));
        alert.window().setInitialFirstResponder(Some(&user));
        let handler = handler.copy();
        view.present_alert(&alert, move |accepted| {
            if !accepted {
                // Shows the server's own "unauthorized" page, as other browsers do.
                return handler.call((
                    NSURLSessionAuthChallengeDisposition::PerformDefaultHandling,
                    std::ptr::null_mut(),
                ));
            }
            let credential = NSURLCredential::credentialWithUser_password_persistence(
                &user.stringValue(),
                &secret.stringValue(),
                NSURLCredentialPersistence::ForSession,
            );
            handler.call((
                NSURLSessionAuthChallengeDisposition::UseCredential,
                Retained::as_ptr(&credential).cast_mut(),
            ))
        });
    }
}

fn menu_item(
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
    mtm: MainThreadMarker,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    item
}

/// AppKit routes Cmd+C and the other editing chords through the main menu, even for an app
/// that never shows one. Without it they reach neither pages nor the sheets' text fields.
pub(super) fn install_edit_menu(app: &NSApplication, mtm: MainThreadMarker) {
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    let shift = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    let plain = shift | NSEventModifierFlags::Option;
    for (title, action, key, modifiers) in [
        ("Undo", sel!(undo:), "z", NSEventModifierFlags::Command),
        ("Redo", sel!(redo:), "z", shift),
        ("Cut", sel!(cut:), "x", NSEventModifierFlags::Command),
        ("Copy", sel!(copy:), "c", NSEventModifierFlags::Command),
        ("Paste", sel!(paste:), "v", NSEventModifierFlags::Command),
        ("Paste and Match Style", sel!(pasteAsPlainText:), "v", plain),
        ("Select All", sel!(selectAll:), "a", NSEventModifierFlags::Command),
    ] {
        edit.addItem(&menu_item(title, action, key, modifiers, mtm));
    }
    edit.addItem(&NSMenuItem::separatorItem(mtm));
    for (title, tag, key, modifiers) in [
        ("Find…", 1, "f", NSEventModifierFlags::Command),
        ("Find Next", 2, "g", NSEventModifierFlags::Command),
        ("Find Previous", 3, "g", shift),
    ] {
        let item = menu_item(title, sel!(findInPage:), key, modifiers, mtm);
        item.setTag(tag);
        edit.addItem(&item);
    }
    edit.addItem(&NSMenuItem::separatorItem(mtm));
    edit.addItem(&menu_item("Print…", sel!(printPage:), "p", NSEventModifierFlags::Command, mtm));
    let main = NSMenu::new(mtm);
    // The first item is always the application menu; this app has nothing to put there.
    main.addItem(&NSMenuItem::new(mtm));
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&edit));
    main.addItem(&holder);
    app.setMainMenu(Some(&main));
}
