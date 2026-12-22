//! Brings up the runtime and the views in it.
use super::*;

pub(super) fn browser_environment_options() -> ICoreWebView2EnvironmentOptions {
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_allow_single_sign_on_using_os_primary_account(true);
    }
    options.into()
}

pub(super) fn start_environment(state: &State) {
    state.borrow_mut().initializing = true;
    let profile = state.borrow().profile.clone();
    let options = browser_environment_options();
    let callback_state = state.clone();
    let result = unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            None,
            &profile,
            &options,
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                move |result, environment| {
                    callback_state.borrow_mut().initializing = false;
                    let pending = std::mem::take(&mut callback_state.borrow_mut().pending);
                    match result.and_then(|_| {
                        environment.ok_or_else(|| windows::core::Error::from(E_POINTER))
                    }) {
                        Ok(environment) => {
                            callback_state.borrow_mut().environment = Some(environment);
                            for command in pending {
                                start_controller(&callback_state, command, None);
                            }
                        }
                        Err(error) => {
                            for command in pending {
                                protocol::failure(command.id, "startup-failed", &error);
                            }
                        }
                    }
                    Ok(())
                },
            )),
        )
    };
    if let Err(error) = result {
        state.borrow_mut().initializing = false;
        for command in std::mem::take(&mut state.borrow_mut().pending) {
            protocol::failure(command.id, "startup-failed", &error);
        }
    }
}

pub(super) fn startup_failure(
    state: &State,
    popup: &Option<PopupRequest>,
    id: u64,
    reason: &str,
    message: impl std::fmt::Display,
) {
    if let Some((_, deferral, opener)) = popup {
        if state.borrow().views.get(&opener.id).is_some_and(|view| Rc::ptr_eq(view, opener)) {
            opener.fail("startup-failed", format!("Could not open the sign-in popup: {message}"));
        }
        if let Err(error) = unsafe { deferral.Complete() } {
            eprintln!("WebView2 popup deferral cleanup failed: {error}");
        }
    } else {
        protocol::failure(id, reason, message);
    }
}

pub(super) fn start_controller(state: &State, command: Command, popup: Option<PopupRequest>) {
    let id = command.view_id.clone().unwrap_or_else(|| format!("clear-{}", command.id));
    let parent = command
        .parent
        .as_ref()
        .and_then(|value| value.parse::<usize>().ok())
        .map(|value| HWND(value as *mut _));
    if command.op != "clear"
        && command.op != "import-profile-cookies"
        && !cookies::is_read(&command.op)
        && parent.is_none_or(|parent| !unsafe { IsWindow(Some(parent)) }.as_bool())
    {
        startup_failure(state, &popup, command.id, "no-window", "Desktop window is closed.");
        return;
    }
    let parent = parent.unwrap_or_default();
    let is_popup = popup.is_some();
    let style = if is_popup {
        WS_OVERLAPPEDWINDOW
    } else if parent.0.is_null() {
        WS_POPUP
    } else {
        WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN
    };
    let mut frame = RECT { left: 0, top: 0, right: 480, bottom: 560 };
    if let Some((args, _, _)) = popup.as_ref() {
        let geometry = unsafe { popup_geometry(parent, args) };
        match geometry {
            Ok(bounds) => frame = bounds,
            Err(error) => {
                startup_failure(state, &popup, command.id, "startup-failed", error);
                return;
            }
        }
    }
    let window = match unsafe {
        CreateWindowExW(
            Default::default(),
            w!("SkiffBrowserHost"),
            w!("Browser"),
            style,
            frame.left,
            frame.top,
            frame.right - frame.left,
            frame.bottom - frame.top,
            if parent.0.is_null() { None } else { Some(parent) },
            None,
            None,
            None,
        )
    } {
        Ok(window) => window,
        Err(error) => {
            startup_failure(state, &popup, command.id, "startup-failed", error);
            return;
        }
    };
    let environment = state.borrow().environment.clone().unwrap();
    let callback_state = state.clone();
    let immediate_popup = popup.clone();
    let response_id = command.id;
    let result = unsafe {
        environment.CreateCoreWebView2Controller(
            window,
            &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |result, controller| {
                    let result = result.and_then(|_| {
                        controller.ok_or_else(|| windows::core::Error::from(E_POINTER))
                    });
                    let result = result.and_then(|controller| {
                        let webview = controller.CoreWebView2()?;
                        let root_id = popup
                            .as_ref()
                            .map(|(_, _, opener)| opener.root_id.clone())
                            .unwrap_or_else(|| id.clone());
                        let view = Rc::new(View {
                            id: id.clone(),
                            root_id,
                            parent,
                            window,
                            controller,
                            webview,
                            history: RefCell::new(HistoryNavigation::default()),
                            closed: Cell::new(false),
                            controller_disposed: Cell::new(false),
                            closing: Cell::new(false),
                            download_starting_token: Cell::new(None),
                            requested: RefCell::new(command.url.clone().unwrap_or_default()),
                            error: RefCell::new(None),
                            bounds: Cell::new(None),
                            popup: is_popup,
                            announced: Cell::new(false),
                            host: Rc::downgrade(&callback_state),
                            fullscreen_window: Cell::new(None),
                            page_zoom_percent: Cell::new(
                                command.page_zoom_percent.unwrap_or(100.0),
                            ),
                            click_once_enabled: command.click_once_enabled == Some(true),
                            activation_url: RefCell::new(None),
                            control_turn: RefCell::new(None),
                            control_chrome: Cell::new(None),
                            cdp_subscriptions: RefCell::new(HashMap::new()),
                            cdp_sessions: RefCell::new(protocol::CdpSessions::default()),
                            cdp_error: RefCell::new(None),
                            navigation_gate: Cell::new(command.navigation_gate == Some(true)),
                            tab_shortcuts: Cell::new(command.tab_shortcuts == Some(true)),
                            tab_modifier_held: Cell::new(false),
                            gate_approvals: RefCell::new(protocol::NavigationApprovals::default()),
                            held_gates: RefCell::new(Vec::new()),
                            favicon: RefCell::new(None),
                            favicon_generation: Cell::new(0),
                            background: Cell::new(false),
                            focused: Cell::new(false),
                            mouse_pressed: Cell::new(false),
                            certificate_error: Cell::new(false),
                            frames: RefCell::new(None),
                        });
                        view.controller.SetIsVisible(false)?;
                        view.webview.Settings()?.SetIsWebMessageEnabled(false)?;
                        view.webview.Settings()?.SetAreDevToolsEnabled(false)?;
                        let percent = view.page_zoom_percent.get();
                        if !protocol::allowed_page_zoom(percent) {
                            return Err(windows::core::Error::from(E_INVALIDARG));
                        }
                        view.controller.SetZoomFactor(percent / 100.0)?;
                        if !is_popup {
                            view.webview.Settings()?.SetIsZoomControlEnabled(false)?;
                            view.webview
                                .Settings()?
                                .cast::<ICoreWebView2Settings5>()?
                                .SetIsPinchZoomEnabled(false)?;
                        }
                        if cookies::is_read(&command.op) {
                            let previous =
                                callback_state.borrow_mut().profile_view.replace(view.clone());
                            cookies::answer_read(&view, &command);
                            return previous.map_or(Ok(()), |view| view.close());
                        }
                        if command.op == "import-profile-cookies" {
                            let imported = cookies::import(
                                &view,
                                command.cookies.as_deref().unwrap_or_default(),
                            );
                            // Keep a controller alive until a replacement can retain session cookies.
                            let cleanup = if imported.is_ok() {
                                let previous =
                                    callback_state.borrow_mut().profile_view.replace(view);
                                previous.map_or(Ok(()), |view| view.close())
                            } else {
                                view.close()
                            };
                            if imported.is_ok() && cleanup.is_ok() {
                                protocol::success(response_id);
                            } else {
                                protocol::failure(
                                    response_id,
                                    "invalid",
                                    "Cookie import failed. Some cookies may have been added.",
                                );
                            }
                            return Ok(());
                        }
                        let profile_view = callback_state.borrow_mut().profile_view.take();
                        if let Some(profile_view) = profile_view {
                            profile_view.close()?;
                        }
                        if command.op == "clear" {
                            clear_profile(view, response_id)?;
                            return Ok(());
                        }
                        if popup.as_ref().is_some_and(|(_, _, opener)| {
                            opener
                                .error
                                .borrow()
                                .as_ref()
                                .is_some_and(|(code, _)| code == "runtime-crashed")
                                || !callback_state
                                    .borrow()
                                    .views
                                    .get(&opener.id)
                                    .is_some_and(|current| Rc::ptr_eq(current, opener))
                        }) {
                            view.close()?;
                            return Err(windows::core::Error::from(E_ABORT));
                        }
                        // Both root and popup views have an initial document pending.
                        view.history.borrow_mut().requested();
                        wire_view(&view, &callback_state)?;
                        WINDOWS.with(|windows| {
                            windows.borrow_mut().insert(window.0 as usize, Rc::downgrade(&view))
                        });
                        let previous = callback_state.borrow_mut().views.remove(&id);
                        if let Some(previous) = previous {
                            previous.close()?;
                        }
                        callback_state.borrow_mut().views.insert(id.clone(), view.clone());
                        if let Some((args, deferral, _)) = popup.as_ref() {
                            let _ = ShowWindow(window, SW_SHOW);
                            let mut client = RECT::default();
                            GetClientRect(window, &mut client)?;
                            view.controller.SetBounds(client)?;
                            view.controller.SetIsVisible(true)?;
                            view.controller
                                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?;
                            args.SetNewWindow(&view.webview)?;
                            args.SetHandled(true)?;
                            view.announced.set(true);
                            protocol::emit(json!({ "event": "popup-opened", "viewId": view.id,
                                "rootId": view.root_id, "url": view.requested.borrow().clone() }));
                            protocol::emit(
                                json!({ "event": "control-focused", "viewId": view.id }),
                            );
                            deferral.Complete()?;
                            view.push();
                        } else {
                            view.navigate(|| {
                                view.webview.Navigate(&HSTRING::from(
                                    command.url.as_deref().unwrap_or_default(),
                                ))
                            })?;
                            protocol::success(response_id);
                        }
                        Ok(())
                    });
                    if let Err(error) = result {
                        let partial = callback_state.borrow_mut().views.remove(&id);
                        if let Some(partial) = partial {
                            if let Err(cleanup) = partial.close() {
                                eprintln!("WebView2 partial startup cleanup failed: {cleanup}");
                            }
                        }
                        if IsWindow(Some(window)).as_bool() {
                            let _ = DestroyWindow(window);
                        }
                        startup_failure(
                            &callback_state,
                            &popup,
                            response_id,
                            "startup-failed",
                            error,
                        );
                    }
                    Ok(())
                },
            )),
        )
    };
    if let Err(error) = result {
        unsafe {
            let _ = DestroyWindow(window);
        }
        startup_failure(state, &immediate_popup, response_id, "startup-failed", error);
    }
}

pub(super) fn clear_profile(view: Rc<View>, id: u64) -> Result<()> {
    unsafe {
        let profile =
            view.webview.cast::<ICoreWebView2_13>()?.Profile()?.cast::<ICoreWebView2Profile2>()?;
        profile.ClearBrowsingDataAll(&ClearBrowsingDataCompletedHandler::create(Box::new(
            move |result| {
                let result = result.and_then(|_| view.close());
                match result {
                    Ok(()) => protocol::success(id),
                    Err(error) => protocol::failure(id, "cleanup-failed", error),
                }
                Ok(())
            },
        )))?;
    }
    Ok(())
}

#[cfg(test)]
mod sso_tests {
    use super::*;

    #[test]
    fn windows_account_sso_is_enabled_by_default() {
        let options = browser_environment_options();
        let mut enabled = BOOL(0);
        unsafe { options.AllowSingleSignOnUsingOSPrimaryAccount(&mut enabled).unwrap() };
        assert!(enabled.as_bool());
    }
}
