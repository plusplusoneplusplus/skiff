//! Where a view sits, and the popup windows of its page.
use super::*;

impl View {
    pub(super) fn control_activity(&self, turn: Option<String>) -> Result<()> {
        if !self.popup || self.closed.get() || !protocol::allowed_control_turn(turn.as_deref()) {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        unsafe {
            if turn.is_some() && self.control_chrome.get().is_none() {
                let label = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!("AI controlling"),
                    WS_CHILD,
                    12,
                    8,
                    180,
                    24,
                    Some(self.window),
                    None,
                    None,
                    None,
                )?;
                let button = match CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("Stop"),
                    WS_CHILD | WS_TABSTOP,
                    200,
                    4,
                    72,
                    30,
                    Some(self.window),
                    Some(HMENU(std::ptr::without_provenance_mut(1))),
                    None,
                    None,
                ) {
                    Ok(button) => button,
                    Err(error) => {
                        let _ = DestroyWindow(label);
                        return Err(error);
                    }
                };
                self.control_chrome.set(Some((label, button)));
            }
            if let Some((label, button)) = self.control_chrome.get() {
                let show = if turn.is_some() { SW_SHOW } else { SW_HIDE };
                let _ = ShowWindow(label, show);
                let _ = ShowWindow(button, show);
                if turn.is_none() && GetFocus() == button {
                    self.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?;
                }
            }
            *self.control_turn.borrow_mut() = turn;
            self.popup_layout()
        }
    }

    pub(super) unsafe fn popup_layout(&self) -> Result<()> {
        let mut rect = RECT::default();
        GetClientRect(self.window, &mut rect)?;
        let dpi = GetDpiForWindow(self.window) as i32;
        let top =
            protocol::control_content_top(rect.bottom, dpi, self.control_turn.borrow().is_some());
        if let Some((label, button)) = self.control_chrome.get() {
            let button_width = 72 * dpi / 96;
            let button_x = (rect.right - button_width - 12 * dpi / 96).max(0);
            SetWindowPos(
                label,
                None,
                12 * dpi / 96,
                8 * dpi / 96,
                (button_x - 24 * dpi / 96).max(0),
                24 * dpi / 96,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            SetWindowPos(
                button,
                None,
                button_x,
                4 * dpi / 96,
                button_width,
                30 * dpi / 96,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
        rect.top = top.min(rect.bottom);
        self.controller.SetBounds(rect)
    }

    pub(super) fn popup_fullscreen(&self, fullscreen: bool) -> Result<()> {
        unsafe {
            if fullscreen && self.fullscreen_window.get().is_none() {
                let mut bounds = RECT::default();
                GetWindowRect(self.window, &mut bounds)?;
                let style = GetWindowLongPtrW(self.window, GWL_STYLE);
                let mut monitor = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if !GetMonitorInfoW(
                    MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                )
                .as_bool()
                {
                    return Err(windows::core::Error::from_thread());
                }
                self.fullscreen_window.set(Some((bounds, style)));
                SetLastError(WIN32_ERROR(0));
                SetWindowLongPtrW(
                    self.window,
                    GWL_STYLE,
                    (style & !(WS_OVERLAPPEDWINDOW.0 as isize)) | WS_POPUP.0 as isize,
                );
                if GetLastError().0 != 0 {
                    return Err(windows::core::Error::from_thread());
                }
                SetWindowPos(
                    self.window,
                    None,
                    monitor.rcMonitor.left,
                    monitor.rcMonitor.top,
                    monitor.rcMonitor.right - monitor.rcMonitor.left,
                    monitor.rcMonitor.bottom - monitor.rcMonitor.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER,
                )?;
            } else if !fullscreen {
                if let Some((bounds, style)) = self.fullscreen_window.take() {
                    SetLastError(WIN32_ERROR(0));
                    SetWindowLongPtrW(self.window, GWL_STYLE, style);
                    if GetLastError().0 != 0 {
                        return Err(windows::core::Error::from_thread());
                    }
                    SetWindowPos(
                        self.window,
                        None,
                        bounds.left,
                        bounds.top,
                        bounds.right - bounds.left,
                        bounds.bottom - bounds.top,
                        SWP_FRAMECHANGED | SWP_NOZORDER,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn layout(&self, bounds: Option<ViewBounds>) -> Result<()> {
        // WebView2 stops drawing a hidden page, so one that works in the background is
        // shown out of sight: a child window left of its parent's edge.
        let background = bounds.is_none() && self.background.get() && !self.popup;
        let previous = self.bounds.replace(bounds);
        unsafe {
            let visible = bounds.is_some() || background;
            if background {
                let mut size = RECT::default();
                self.controller.Bounds(&mut size)?;
                if previous.is_none() && size.right <= 0 {
                    (size.right, size.bottom) = (1024, 768);
                }
                position_browser_window(self.window, -size.right - 64, 0, size.right, size.bottom)?;
                self.controller.SetBounds(size)?;
            }
            if let Some(bounds) = bounds {
                let scale = GetDpiForWindow(self.parent) as f64 / 96.0;
                let scaled = |value: f64| (value * scale.max(1.0)).round() as i32;
                let width = scaled(bounds.width).max(1);
                let height = scaled(bounds.height).max(1);
                // The screen origin is already physical; only viewport bounds need DPI scaling.
                let origin = match bounds.content_origin {
                    Some(origin) => browser_content_origin(self.parent, origin)?,
                    None => POINT::default(),
                };
                position_browser_window(
                    self.window,
                    origin.x + scaled(bounds.x),
                    origin.y + scaled(bounds.y),
                    width,
                    height,
                )?;
                self.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                })?;
                self.controller.NotifyParentWindowPositionChanged()?;
            }
            self.controller.SetIsVisible(visible)?;
            let _ = ShowWindow(self.window, if visible { SW_SHOW } else { SW_HIDE });
        }
        Ok(())
    }
}

pub(super) unsafe fn browser_content_origin(
    parent: HWND,
    origin: protocol::Point,
) -> Result<POINT> {
    let mut point = POINT { x: origin.x.round() as i32, y: origin.y.round() as i32 };
    ScreenToClient(parent, &mut point).ok()?;
    Ok(point)
}

pub(super) unsafe fn position_browser_window(
    window: HWND,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<()> {
    // Electron's renderer is a sibling HWND and otherwise covers the native view.
    SetWindowPos(window, Some(HWND_TOP), x, y, width, height, SWP_NOACTIVATE)
}

pub(super) unsafe fn popup_geometry(
    parent: HWND,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<RECT> {
    let features = args.WindowFeatures()?;
    let mut has_size = BOOL(0);
    let mut has_position = BOOL(0);
    features.HasSize(&mut has_size)?;
    features.HasPosition(&mut has_position)?;
    let scale = (GetDpiForWindow(parent) as f64 / 96.0).max(1.0);
    let scaled = |value: u32| (value.min(8192) as f64 * scale).round() as i32;
    let (mut width, mut height) = (480, 560);
    if has_size.as_bool() {
        let (mut requested_width, mut requested_height) = (0, 0);
        features.Width(&mut requested_width)?;
        features.Height(&mut requested_height)?;
        if requested_width > 0 {
            width = scaled(requested_width).max(100);
        }
        if requested_height > 0 {
            height = scaled(requested_height).max(100);
        }
    }
    let mut owner = RECT::default();
    GetWindowRect(parent, &mut owner)?;
    let (mut left, mut top) = (
        owner.left + (owner.right - owner.left - width) / 2,
        owner.top + (owner.bottom - owner.top - height) / 2,
    );
    if has_position.as_bool() {
        let (mut requested_left, mut requested_top) = (0, 0);
        features.Left(&mut requested_left)?;
        features.Top(&mut requested_top)?;
        left = scaled(requested_left);
        top = scaled(requested_top);
    }
    Ok(RECT { left, top, right: left + width, bottom: top + height })
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::ClientToScreen;

    struct TestWindow(HWND);

    impl TestWindow {
        unsafe fn new(parent: Option<HWND>, width: i32, height: i32) -> Self {
            Self(
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!(""),
                    if parent.is_some() { WS_CHILD } else { WS_POPUP },
                    0,
                    0,
                    width,
                    height,
                    parent,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            )
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0).unwrap() };
        }
    }

    #[test]
    fn browser_origin_tracks_renderer_offsets_without_scaling_screen_coordinates() {
        unsafe {
            let parent = TestWindow::new(None, 640, 480);
            let browser = TestWindow::new(Some(parent.0), 1, 1);
            for (left, top) in [(0, 26), (15, 52), (0, 0)] {
                let mut screen_origin = POINT { x: left, y: top };
                ClientToScreen(parent.0, &mut screen_origin).ok().unwrap();
                let origin = browser_content_origin(
                    parent.0,
                    protocol::Point { x: screen_origin.x.into(), y: screen_origin.y.into() },
                )
                .unwrap();
                assert_eq!((origin.x, origin.y), (left, top));
                position_browser_window(browser.0, origin.x + 10, origin.y + 111, 300, 200)
                    .unwrap();
                let mut rect = RECT::default();
                GetWindowRect(browser.0, &mut rect).unwrap();
                assert_eq!((rect.left, rect.top), (screen_origin.x + 10, screen_origin.y + 111));
            }
        }
    }

    #[test]
    fn browser_layout_raises_above_renderer_without_activating_or_unhiding() {
        unsafe {
            let parent = TestWindow::new(None, 640, 480);
            let browser = TestWindow::new(Some(parent.0), 1, 1);
            let renderer = TestWindow::new(Some(parent.0), 640, 480);
            SetWindowPos(
                renderer.0,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            assert_eq!(GetWindow(parent.0, GW_CHILD).unwrap(), renderer.0);
            let active = GetForegroundWindow();

            position_browser_window(browser.0, 50, 60, 300, 200).unwrap();
            assert_eq!(GetWindow(parent.0, GW_CHILD).unwrap(), browser.0);
            assert_eq!(GetForegroundWindow(), active);
            assert_eq!(GetWindowLongPtrW(browser.0, GWL_STYLE) & WS_VISIBLE.0 as isize, 0);
            let mut rect = RECT::default();
            GetClientRect(browser.0, &mut rect).unwrap();
            assert_eq!((rect.right, rect.bottom), (300, 200));

            // Restoring a tab repairs stacking after Electron raises its surface.
            SetWindowPos(
                renderer.0,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            position_browser_window(browser.0, 50, 60, 400, 250).unwrap();
            assert_eq!(GetWindow(parent.0, GW_CHILD).unwrap(), browser.0);
            assert_eq!(GetForegroundWindow(), active);
        }
    }
}
