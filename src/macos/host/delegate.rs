//! What WebKit reports and asks about a view's page.
use super::*;

pub(super) struct DelegateIvars {
    pub(super) view_id: String,
}

define_class!(
    /// Navigation delegate and KVO observer for one view. It holds only the view id and
    /// resolves the view per callback, so a closed view's late callbacks are dropped.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SkiffBrowserNavigationDelegate"]
    #[ivars = DelegateIvars]
    pub(super) struct NavigationDelegate;

    unsafe impl NSObjectProtocol for NavigationDelegate {}

    unsafe impl WKNavigationDelegate for NavigationDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // `<a download>`: saved through main's approval, which the Save dialog gates.
            if unsafe { action.shouldPerformDownload() } {
                handler.call((WKNavigationActionPolicy::Download,));
                return;
            }
            // Main-frame documents stay HTTP(S); subframes may use about:/data: documents.
            let main_frame = unsafe { action.targetFrame() }.is_some_and(|frame| unsafe { frame.isMainFrame() });
            let url = url_string(unsafe { action.request() }.URL().as_deref());
            let allowed = !main_frame || protocol::allowed_url(&url, true);
            // Cmd+click on a link opens a tab like WebView2's Ctrl+click.
            let new_tab = main_frame
                && unsafe { action.navigationType() } == WKNavigationType::LinkActivated
                && unsafe { action.modifierFlags() }.contains(NSEventModifierFlags::Command);
            if allowed && new_tab {
                self.with_view(|view| view.new_tab(&url));
                handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            }
            if allowed && main_frame && protocol::restricted_port(&url) {
                handler.call((WKNavigationActionPolicy::Cancel,));
                self.with_view(|view| view.refuse(&url, protocol::RESTRICTED_PORT_ERROR));
                return;
            }
            if allowed && main_frame {
                let Some(view) = self.view() else {
                    handler.call((WKNavigationActionPolicy::Cancel,));
                    return;
                };
                if view.hold_for_gate(&url, action, handler) {
                    return;
                }
                *view.policy_url.borrow_mut() = url.clone();
            }
            handler.call((if allowed { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _web_view: &WKWebView,
            response: &WKNavigationResponse,
            handler: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let (can_show, native) = unsafe { (response.canShowMIMEType(), response.response()) };
            let disposition = native
                .downcast_ref::<NSHTTPURLResponse>()
                .and_then(|http| http.valueForHTTPHeaderField(&NSString::from_str("Content-Disposition")))
                .map(|value| value.to_string());
            let download = protocol::download_response(can_show, disposition.as_deref());
            handler.call((if download { WKNavigationResponsePolicy::Download } else { WKNavigationResponsePolicy::Allow },));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn action_download(&self, _web_view: &WKWebView, _action: &WKNavigationAction, download: &WKDownload) {
            self.became_download(download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn response_download(&self, _web_view: &WKWebView, _response: &WKNavigationResponse, download: &WKDownload) {
            self.became_download(download);
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>) {
            self.with_view(|view| view.started(navigation));
        }

        #[unsafe(method(webView:didReceiveServerRedirectForProvisionalNavigation:))]
        fn did_redirect(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>) {
            self.with_view(|view| view.started(navigation));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.with_view(|view| {
                view.provisional.set(false);
                view.end_find();
                *view.committed_url.borrow_mut() = url_string(unsafe { view.webview.URL() }.as_deref());
                view.history.borrow_mut().source_changed(true);
                view.push();
            });
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>) {
            self.with_view(|view| view.completed(navigation, None));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>, error: &NSError) {
            self.with_view(|view| view.completed(navigation, Some(error)));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>, error: &NSError) {
            self.with_view(|view| view.completed(navigation, Some(error)));
        }

        #[unsafe(method(webView:didReceiveAuthenticationChallenge:completionHandler:))]
        fn challenge(
            &self,
            _web_view: &WKWebView,
            challenge: &NSURLAuthenticationChallenge,
            handler: &block2::DynBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
        ) {
            self.page_sign_in(challenge, handler);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_terminate(&self, _web_view: &WKWebView) {
            self.with_view(|view| view.fail("runtime-crashed", "Browser page crashed. Reload to recover."));
        }
    }

    unsafe impl WKUIDelegate for NavigationDelegate {
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert_panel(&self, _web_view: &WKWebView, message: &NSString, frame: &WKFrameInfo, handler: &block2::DynBlock<dyn Fn()>) {
            self.page_message(message, frame, handler);
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm_panel(&self, _web_view: &WKWebView, message: &NSString, frame: &WKFrameInfo, handler: &block2::DynBlock<dyn Fn(Bool)>) {
            self.page_confirm(message, frame, handler);
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt_panel(
            &self,
            _web_view: &WKWebView,
            prompt: &NSString,
            default: Option<&NSString>,
            frame: &WKFrameInfo,
            handler: &block2::DynBlock<dyn Fn(*mut NSString)>,
        ) {
            self.page_prompt(prompt, default, frame, handler);
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn media_capture(
            &self,
            _web_view: &WKWebView,
            origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            kind: WKMediaCaptureType,
            handler: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            self.page_capture(origin, kind, handler);
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_panel(
            &self,
            _web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            handler: &block2::DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            self.page_upload(parameters, handler);
        }

        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            self.create_web_view_for(configuration, action, features)
        }

        #[unsafe(method(webViewDidClose:))]
        fn did_close(&self, _web_view: &WKWebView) {
            // `window.close()`; only popups close themselves, tabs stay owned by main.
            if let Some(view) = self.view().filter(|view| view.popup) {
                discard(&view);
            }
        }
    }

    unsafe impl NSWindowDelegate for NavigationDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            // The user closed a popup window with its close button or Cmd+W.
            if let Some(view) = self.view().filter(|view| view.popup) {
                discard(&view);
            }
        }
    }

    impl NavigationDelegate {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            let key = key_path.map(|key| key.to_string()).unwrap_or_default();
            self.with_view(|view| view.observed(&key));
        }

        /// The popup's native Stop button.
        #[unsafe(method(controlStop:))]
        fn control_stop(&self, _sender: Option<&AnyObject>) {
            self.with_view(|view| view.control_stop());
        }
    }
);

impl NavigationDelegate {
    pub(super) fn new(view_id: &str, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { view_id: view_id.to_string() });
        unsafe { msg_send![super(this), init] }
    }

    pub(super) fn create_web_view_for(
        &self,
        configuration: &WKWebViewConfiguration,
        action: &WKNavigationAction,
        features: &WKWindowFeatures,
    ) -> Option<Retained<WKWebView>> {
        let popup = unsafe {
            protocol::popup_window(
                features.width().is_some() || features.height().is_some(),
                features.x().is_some() || features.y().is_some(),
                features.toolbarsVisibility().map(|visible| visible.boolValue()),
            )
        };
        let url = url_string(unsafe { action.request() }.URL().as_deref());
        let opener = self.view()?;
        if !popup {
            opener.new_tab(&url);
            return None;
        }
        let number = |value: Option<Retained<objc2_foundation::NSNumber>>| {
            value.map(|value| value.doubleValue())
        };
        let (size, position) = unsafe {
            (
                (number(features.width()), number(features.height())),
                (number(features.x()), number(features.y())),
            )
        };
        // WebKit treats None as a blocked window.
        open_popup(&opener, configuration, &url, size, position, main_thread())
    }

    pub(super) fn became_download(&self, download: &WKDownload) {
        match self.view() {
            Some(view) => downloads::begin(&view, download, main_thread()),
            None => unsafe { download.cancel(None) },
        }
    }

    pub(super) fn view(&self) -> Option<Rc<View>> {
        let view = VIEWS.with(|views| views.borrow().get(&self.ivars().view_id).cloned());
        view.filter(|view| !view.closed.get())
    }

    pub(super) fn with_view(&self, action: impl FnOnce(&View)) {
        if let Some(view) = self.view() {
            action(&view);
        }
    }
}
