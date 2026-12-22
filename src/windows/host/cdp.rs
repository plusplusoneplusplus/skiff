//! The caller's own DevTools calls and event subscriptions.
use super::*;

impl View {
    pub(super) fn clear_cdp_subscriptions(&self) -> Result<()> {
        let subscriptions = std::mem::take(&mut *self.cdp_subscriptions.borrow_mut());
        self.cdp_sessions.borrow_mut().clear();
        *self.cdp_error.borrow_mut() = None;
        complete_cleanup(subscriptions.values().map(|(receiver, token)| unsafe {
            receiver.remove_DevToolsProtocolEventReceived(*token)
        }))
    }

    pub(super) fn cdp_failure(&self, reason: &str, message: &str) {
        if self.closed.get() || self.cdp_error.borrow().is_some() {
            return;
        }
        *self.cdp_error.borrow_mut() = Some(message.to_string());
        self.cdp_sessions.borrow_mut().clear();
        protocol::emit(
            json!({ "event": "cdp-error", "viewId": self.id, "reason": reason, "message": message }),
        );
    }

    pub(super) fn cdp_subscribe(self: &Rc<Self>, method: &str, enabled: bool) -> Result<()> {
        if !protocol::CDP_EVENTS.contains(&method) || self.closed.get() {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        if !enabled {
            let removed = self.cdp_subscriptions.borrow_mut().remove(method);
            if self.cdp_subscriptions.borrow().is_empty() {
                self.cdp_sessions.borrow_mut().clear();
                *self.cdp_error.borrow_mut() = None;
            }
            return removed.map_or(Ok(()), |(receiver, token)| unsafe {
                receiver.remove_DevToolsProtocolEventReceived(token)
            });
        }
        if self.cdp_subscriptions.borrow().contains_key(method) {
            return Ok(());
        }
        // Session dispatch and event SessionId arrived together in supported runtimes.
        self.webview.cast::<ICoreWebView2_11>()?;
        let receiver =
            unsafe { self.webview.GetDevToolsProtocolEventReceiver(&HSTRING::from(method))? };
        let weak = Rc::downgrade(self);
        let method_name = method.to_string();
        let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
            move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                if view.closed.get()
                    || view.cdp_error.borrow().is_some()
                    || !view.cdp_subscriptions.borrow().contains_key(&method_name)
                {
                    return Ok(());
                }
                if args.cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>().is_err() {
                    view.cdp_failure("native-unavailable", "unsupported-runtime: frame control requires WebView2 session-qualified CDP events; selected engine unchanged.");
                    return Ok(());
                }
                match devtools_event(&args) {
                    Ok((session, params)) => {
                        let event = view.cdp_sessions.borrow_mut().event(
                            &view.id,
                            &method_name,
                            &params,
                            session.as_deref(),
                        );
                        match event {
                            Ok(Some(event)) => protocol::emit(event),
                            Ok(None) => {}
                            Err(message) => view.cdp_failure("invalid", message),
                        }
                    }
                    Err(_) => view.cdp_failure("invalid", "WebView2 could not read a CDP event."),
                }
                Ok(())
            },
        ));
        let mut token = 0;
        unsafe {
            receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)?;
        }
        self.cdp_subscriptions.borrow_mut().insert(method.to_string(), (receiver, token));
        Ok(())
    }
}

/// The session a DevTools event belongs to, none for the page's own, and its parameters.
pub(super) fn devtools_event(
    args: &ICoreWebView2DevToolsProtocolEventReceivedEventArgs,
) -> Result<(Option<String>, String)> {
    let mut session = PWSTR::null();
    let mut params = PWSTR::null();
    unsafe {
        args.cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>()?
            .SessionId(&mut session)?;
        let session = CoTaskMemPWSTR::from(session).to_string();
        args.ParameterObjectAsJson(&mut params)?;
        let params = CoTaskMemPWSTR::from(params).to_string();
        Ok(((!session.is_empty()).then_some(session), params))
    }
}
