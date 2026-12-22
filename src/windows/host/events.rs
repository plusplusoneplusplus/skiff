//! What the runtime reports and asks about a view's page.
use super::*;

pub(super) fn wire_view(view: &Rc<View>, state: &State) -> Result<()> {
    let weak = Rc::downgrade(view);
    let mut token = 0;
    unsafe {
        view.webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                if view.closed.get() {
                    args.SetCancel(true)?;
                    return Ok(());
                }
                if let Some(host) = view.host.upgrade() {
                    let downloads = host.borrow().downloads.clone();
                    native_downloads::cancel_view(&downloads, &view, true);
                }
                let mut url = PWSTR::null();
                let mut navigation_id = 0;
                args.NavigationId(&mut navigation_id)?;
                args.Uri(&mut url)?;
                let url = CoTaskMemPWSTR::from(url).to_string();
                if view.click_once_enabled {
                    let mut redirected = BOOL(0);
                    args.IsRedirected(&mut redirected)?;
                    if !redirected.as_bool() {
                        *view.activation_url.borrow_mut() = Some(url.clone());
                    }
                    if crate::windows::clickonce::deployment_url(&url) {
                        args.SetCancel(true)?;
                        view.history.borrow_mut().invalidate();
                        let original = view.activation_url.borrow().clone()
                            .filter(|value| crate::windows::clickonce::valid_url(value))
                            .unwrap_or_else(|| url.clone());
                        protocol::emit(json!({ "event": "application", "viewId": view.id, "kind": "navigation", "url": original, "deploymentUrl": url }));
                        view.push();
                        return Ok(());
                    }
                }
                if view.navigation_gate.get() {
                    let mut redirected = BOOL(0);
                    args.IsRedirected(&mut redirected)?;
                    let mut kind = COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT;
                    if let Ok(args) = args.cast::<ICoreWebView2NavigationStartingEventArgs3>() {
                        args.NavigationKind(&mut kind)?;
                    }
                    let approved = view.gate_approvals.borrow().contains(&url);
                    let mut current = PWSTR::null();
                    view.webview.Source(&mut current)?;
                    let current = CoTaskMemPWSTR::from(current).to_string();
                    let new_document = redirected.as_bool()
                        || (kind != COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD
                            && kind != COREWEBVIEW2_NAVIGATION_KIND_RELOAD);
                    if !approved && protocol::gate_navigation(&current, &url, new_document) {
                        // WebView2 has no navigation deferral: block before any request and
                        // load the address again once main approves it.
                        args.SetCancel(true)?;
                        view.history.borrow_mut().started(navigation_id);
                        view.hold_for_gate(&url);
                        return Ok(());
                    }
                }
                view.history.borrow_mut().started(navigation_id);
                if view.click_once_enabled {
                    protocol::emit(json!({ "event": "document-starting", "viewId": view.id }));
                }
                if !allowed_document(&url) {
                    args.SetCancel(true)?;
                    return Ok(());
                }
                *view.requested.borrow_mut() = url;
                *view.error.borrow_mut() = None;
                // A new document never inherits the previous site's icon.
                view.clear_favicon();
                view.push();
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                if view.closed.get() {
                    return Ok(());
                }
                let mut navigation_id = 0;
                args.NavigationId(&mut navigation_id)?;
                if !view.popup {
                    view.controller.SetZoomFactor(view.page_zoom_percent.get() / 100.0)?;
                }
                let mut success = BOOL(0);
                args.IsSuccess(&mut success)?;
                let visit = view.history.borrow_mut().completed(navigation_id, success.as_bool());
                let Some(visit) = visit else {
                    return Ok(());
                };
                if !success.as_bool() {
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                    args.WebErrorStatus(&mut status)?;
                    view.certificate_error.set(matches!(
                        status,
                        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
                            | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
                            | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
                            | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID
                    ));
                    if status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                        *view.error.borrow_mut() = Some((
                            "navigation-failed".into(),
                            format!("Navigation failed ({})", status.0),
                        ));
                    }
                }
                if visit {
                    view.push_history(true)?;
                }
                view.push();
                // FaviconChanged is not raised when the next document keeps the same icon URI.
                if success.as_bool() {
                    view.request_favicon()?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                if view.closed.get() {
                    return Ok(());
                }
                let mut new_document = BOOL(0);
                args.IsNewDocument(&mut new_document)?;
                if view.history.borrow_mut().source_changed(new_document.as_bool()) {
                    view.push_history(true)?;
                }
                view.push();
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.push();
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    if view.closed.get() {
                        return Ok(());
                    }
                    if view.history.borrow().title_changed() {
                        view.push_history(false)?;
                    }
                    if view.popup {
                        let mut title = PWSTR::null();
                        view.webview.DocumentTitle(&mut title)?;
                        let title = CoTaskMemPWSTR::from(title);
                        SetWindowTextW(view.window, *title.as_ref().as_pcwstr())?;
                    }
                    view.push();
                }
                Ok(())
            })),
            &mut token,
        )?;
        if let (false, Ok(webview)) = (view.popup, view.webview.cast::<ICoreWebView2_15>()) {
            let weak = Rc::downgrade(view);
            webview.add_FaviconChanged(
                &FaviconChangedEventHandler::create(Box::new(move |_, _| match weak.upgrade() {
                    Some(view) => view.request_favicon(),
                    None => Ok(()),
                })),
                &mut token,
            )?;
        }
        let weak = Rc::downgrade(view);
        view.webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                args.PermissionKind(&mut kind)?;
                // The runtime asks the user about these, if there is one looking.
                let asks = matches!(
                    kind,
                    COREWEBVIEW2_PERMISSION_KIND_CAMERA
                        | COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
                        | COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION
                        | COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
                        | COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ
                );
                if !asks || !weak.upgrade().is_some_and(|view| view.can_ask()) {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                // Clipboard write and fullscreen use the normal secure-context/gesture rules.
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                if let Some(view) = weak.upgrade() {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                    if let Some(args) = args {
                        let _ = args.ProcessFailedKind(&mut kind);
                    }
                    if !protocol::page_process_failed(kind.0) {
                        eprintln!("WebView2 process failed ({}); the runtime recovers it.", kind.0);
                        return Ok(());
                    }
                    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                        if let Some(host) = view.host.upgrade() {
                            let downloads = host.borrow().downloads.clone();
                            native_downloads::fail_all(&downloads);
                        }
                    }
                    view.fail(
                        "runtime-crashed",
                        format!("WebView2 process failed ({}). Retry.", kind.0),
                    );
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.focused.set(true);
                    if !view.closed.get() {
                        protocol::emit(json!({ "event": "control-focused", "viewId": view.id }));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.focused.set(false);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()); };
                args.SetCancel(true)?;
                args.SetHandled(true)?;
                let Some(view) = weak.upgrade() else { return Ok(()); };
                if !native_downloads::live(&view) {
                    return Ok(());
                }
                let handle = || -> Result<()> {
                    let mut url = PWSTR::null();
                    let operation = args.DownloadOperation()?;
                    operation.Uri(&mut url)?;
                    let url = CoTaskMemPWSTR::from(url).to_string();
                    if view.click_once_enabled {
                        let mut mime = PWSTR::null();
                        operation.MimeType(&mut mime)?;
                        let mime = CoTaskMemPWSTR::from(mime).to_string();
                        if crate::windows::clickonce::deployment_download(&url, &mime) {
                            let original = view.activation_url.borrow().clone()
                                .filter(|value| view.history.borrow().loading()
                                    && *view.requested.borrow() == url
                                    && crate::windows::clickonce::valid_url(value))
                                .unwrap_or_else(|| url.clone());
                            view.history.borrow_mut().invalidate();
                            protocol::emit(json!({ "event": "application", "viewId": view.id, "kind": "download", "url": original, "deploymentUrl": url, "mimeType": mime }));
                            view.push();
                            return Ok(());
                        }
                    }
                    if let Some(host) = view.host.upgrade() {
                        let downloads = host.borrow().downloads.clone();
                        native_downloads::starting(&downloads, view.clone(), &args, operation, &url)?;
                    }
                    Ok(())
                };
                if handle().is_err() {
                    protocol::emit(json!({ "event": "download-error", "viewId": view.id }));
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.download_starting_token.set(Some(token));
        let weak = Rc::downgrade(view);
        view.controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                if view.closed.get() || view.popup || view.bounds.get().is_none() {
                    return Ok(());
                }
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                let mut key = 0;
                args.KeyEventKind(&mut kind)?;
                args.VirtualKey(&mut key)?;
                let key_down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                let held = |key: VIRTUAL_KEY| GetKeyState(key.0 as i32) < 0;
                let keys = protocol::Modifiers {
                    primary: held(VK_CONTROL),
                    shift: held(VK_SHIFT),
                    other: held(VK_MENU),
                };
                // Letters and top-row digits are their own virtual key codes.
                let shortcut = u8::try_from(key).ok().filter(|_| key_down).and_then(|key| {
                    protocol::shortcut(char::from(key), keys, view.tab_shortcuts.get())
                });
                if view.tab_shortcuts.get() && !matches!(shortcut, Some(protocol::Shortcut::Tab(_)))
                {
                    let control = key == u32::from(VK_CONTROL.0);
                    let report = (control || key_down)
                        .then(|| {
                            protocol::tab_modifier_report(
                                control.then_some(key_down),
                                view.tab_modifier_held.get(),
                            )
                        })
                        .flatten();
                    if let Some(held) = report {
                        view.tab_modifier_held.set(held);
                        protocol::emit(
                            json!({ "event": "tab-modifier", "viewId": view.id, "held": held }),
                        );
                    }
                }
                let Some(shortcut) = shortcut else {
                    return Ok(());
                };
                args.SetHandled(true)?;
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                args.PhysicalKeyStatus(&mut status)?;
                if !status.WasKeyDown.as_bool() {
                    protocol::emit(shortcut.message(&view.id));
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.controller.add_MoveFocusRequested(
            &MoveFocusRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(view) = weak.upgrade() {
                    if view.closed.get() {
                        return Ok(());
                    }
                    if view.popup {
                        if view.control_turn.borrow().is_some() {
                            if let Some((_, button)) = view.control_chrome.get() {
                                if let Some(args) = args {
                                    args.SetHandled(true)?;
                                }
                                let _ = SetFocus(Some(button));
                            }
                        }
                        return Ok(());
                    }
                    if let Some(args) = args {
                        args.SetHandled(true)?;
                    }
                    protocol::emit(json!({ "event": "focus-host", "viewId": view.root_id }));
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_ContainsFullScreenElementChanged(&ContainsFullScreenElementChangedEventHandler::create(Box::new(move |_, _| {
            if let Some(view) = weak.upgrade() {
                if view.closed.get() { return Ok(()); }
                let mut fullscreen = BOOL(0);
                view.webview.ContainsFullScreenElement(&mut fullscreen)?;
                if view.popup { return view.popup_fullscreen(fullscreen.as_bool()); }
                protocol::emit(json!({ "event": "fullscreen", "viewId": view.root_id, "fullscreen": fullscreen.as_bool() }));
            }
            Ok(())
        })), &mut token)?;
        let weak = Rc::downgrade(view);
        let callback_state = Rc::downgrade(state);
        view.webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let (Some(view), Some(args)) = (weak.upgrade(), args) else {
                    return Ok(());
                };
                let Some(callback_state) = callback_state.upgrade() else {
                    return Ok(());
                };
                args.SetHandled(true)?;
                if view.closed.get() {
                    return Ok(());
                }
                let mut url = PWSTR::null();
                args.Uri(&mut url)?;
                let url = CoTaskMemPWSTR::from(url).to_string();
                if view.click_once_enabled && crate::windows::clickonce::deployment_url(&url) {
                    protocol::emit(json!({ "event": "application", "viewId": view.id, "kind": "new-window", "url": url }));
                    return Ok(());
                }
                let features = args.WindowFeatures()?;
                let mut size = BOOL(0);
                let mut position = BOOL(0);
                let mut toolbar = BOOL(0);
                features.HasSize(&mut size)?;
                features.HasPosition(&mut position)?;
                features.ShouldDisplayToolbar(&mut toolbar)?;
                let popup = size.as_bool() || position.as_bool() || !toolbar.as_bool();
                if !(popup && allowed_document(&url) || allowed_url(&url, false)) {
                    return Ok(());
                }
                if !popup {
                    protocol::emit(
                        json!({ "event": "new-tab", "viewId": view.root_id, "url": url }),
                    );
                    return Ok(());
                }
                let deferral = args.GetDeferral()?;
                let mut host = callback_state.borrow_mut();
                host.next_popup += 1;
                let id = format!("{}:popup:{}", view.root_id, host.next_popup);
                drop(host);
                let command = Command {
                    op: "open".into(),
                    view_id: Some(id),
                    parent: Some((view.parent.0 as usize).to_string()),
                    url: Some(url),
                    page_zoom_percent: Some(view.page_zoom_percent.get()),
                    click_once_enabled: Some(view.click_once_enabled),
                    navigation_gate: Some(view.navigation_gate.get()),
                    ..Command::default()
                };
                start_controller(&callback_state, command, Some((args, deferral, view.clone())));
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(view);
        view.webview.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    if view.popup {
                        view.close()?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}
