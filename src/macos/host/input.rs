//! Keys the user presses and input an agent sends.
use super::*;

pub(super) fn synthesized_key(event: &NSEvent) -> bool {
    let time = event.timestamp();
    SYNTHESIZED_KEYS.with(|keys| keys.borrow().contains(&time))
}

pub(super) fn remember_synthesized_key(time: f64) {
    SYNTHESIZED_KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        if keys.len() >= 32 {
            keys.remove(0);
        }
        keys.push(time);
    });
}

pub(super) fn modifier_flags(mask: u32) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    for (bit, flag) in [
        (1, NSEventModifierFlags::Option),
        (2, NSEventModifierFlags::Control),
        (4, NSEventModifierFlags::Command),
        (8, NSEventModifierFlags::Shift),
    ] {
        if mask & bit != 0 {
            flags |= flag;
        }
    }
    flags
}

impl View {
    /// Turns browser chords into requests for main; true when the page must not get the key.
    /// Only placed views report, like WebView2, so a hidden view never switches tabs.
    pub(super) fn key_event(&self, event: &NSEvent) -> bool {
        let kind = event.r#type();
        if self.closed.get()
            || synthesized_key(event)
            || self.placement.get().bounds.is_none()
            || !matches!(kind, NSEventType::KeyDown | NSEventType::FlagsChanged)
        {
            return false;
        }
        let flags = event.modifierFlags();
        let keys = protocol::Modifiers {
            primary: flags.contains(NSEventModifierFlags::Command),
            shift: flags.contains(NSEventModifierFlags::Shift),
            other: flags.intersects(NSEventModifierFlags::Option | NSEventModifierFlags::Control),
        };
        let shortcut = if kind == NSEventType::KeyDown {
            let chars =
                event.charactersIgnoringModifiers().map(|c| c.to_string()).unwrap_or_default();
            let key = protocol::shortcut_key(event.keyCode(), &chars);
            protocol::shortcut(key, keys, self.tab_shortcuts.get())
        } else {
            None
        };
        if self.tab_shortcuts.get() && !matches!(shortcut, Some(protocol::Shortcut::Tab(_))) {
            let modifier_change = kind == NSEventType::FlagsChanged;
            if let Some(held) = protocol::tab_modifier_report(
                modifier_change.then_some(keys.primary),
                self.tab_modifier_held.get(),
            ) {
                self.tab_modifier_held.set(held);
                protocol::emit(json!({ "event": "tab-modifier", "viewId": self.id, "held": held }));
            }
        }
        let Some(shortcut) = shortcut else {
            return false;
        };
        if !event.isARepeat() {
            protocol::emit(shortcut.message(&self.id));
        }
        true
    }

    pub(super) fn set_tab_shortcuts(&self, enabled: bool) {
        self.tab_shortcuts.set(enabled);
        if !enabled && self.tab_modifier_held.replace(false) {
            protocol::emit(json!({ "event": "tab-modifier", "viewId": self.id, "held": false }));
        }
    }

    /// A viewport CSS point in the panel's window coordinates.
    pub(super) fn window_point(&self, x: f64, y: f64) -> NSPoint {
        let zoom = unsafe { self.webview.pageZoom() };
        let mut point = NSPoint::new(x * zoom, y * zoom);
        if !self.webview.isFlipped() {
            point.y = self.webview.bounds().size.height - point.y;
        }
        self.webview.convertPoint_toView(point, None)
    }

    /// Delivers one synthesized event straight to the web view, never through the panel,
    /// so it works while the panel is off-screen and never makes the panel key.
    pub(super) fn input(
        &self,
        input: &protocol::Input,
        mtm: MainThreadMarker,
    ) -> Result<(), &'static str> {
        let time = NSProcessInfo::processInfo().systemUptime();
        let window = self.panel.windowNumber();
        input.check()?;
        match input {
            protocol::Input::Mouse { action, x, y, click_count, delta_x, delta_y } => {
                let location = self.window_point(*x, *y);
                if *action == protocol::MouseAction::Wheel {
                    return self.wheel(
                        location,
                        delta_x.unwrap_or(0.0),
                        delta_y.unwrap_or(0.0),
                        mtm,
                    );
                }
                let pressed = self.mouse_pressed.get();
                let kind = match action {
                    protocol::MouseAction::Move if pressed => NSEventType::LeftMouseDragged,
                    protocol::MouseAction::Move => NSEventType::MouseMoved,
                    protocol::MouseAction::Down => NSEventType::LeftMouseDown,
                    _ => NSEventType::LeftMouseUp,
                };
                let clicks = click_count.unwrap_or(0).clamp(0, 3) as isize;
                let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                    kind, location, NSEventModifierFlags::empty(), time, window, None, 0, clicks,
                    if kind == NSEventType::LeftMouseDown { 1.0 } else { 0.0 },
                ).ok_or("Input event unavailable.")?;
                match kind {
                    NSEventType::LeftMouseDown => {
                        self.mouse_pressed.set(true);
                        self.webview.mouseDown(&event)
                    }
                    NSEventType::LeftMouseUp => {
                        self.mouse_pressed.set(false);
                        self.webview.mouseUp(&event)
                    }
                    NSEventType::LeftMouseDragged => self.webview.mouseDragged(&event),
                    _ => self.webview.mouseMoved(&event),
                }
            }
            protocol::Input::Key {
                action,
                key,
                code,
                modifiers,
                text,
                unmodified_text,
                commands,
            } => {
                let key = key.as_deref().unwrap_or_default();
                let characters = protocol::key_characters(key, protocol::key_text(text));
                let unmodified = protocol::key_text(unmodified_text)
                    .map_or_else(|| characters.clone(), str::to_string);
                let key_code = code
                    .as_deref()
                    .and_then(protocol::mac_key_code)
                    .or_else(|| protocol::mac_key_code(&protocol::letter_code(&characters)?))
                    .unwrap_or(0);
                let flags = modifier_flags(modifiers.unwrap_or(0));
                let make = |kind: NSEventType| {
                    remember_synthesized_key(time);
                    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                        kind, NSPoint::new(0.0, 0.0), flags, time, window, None,
                        &NSString::from_str(&characters), &NSString::from_str(&unmodified), false, key_code,
                    ).ok_or("Input event unavailable.")
                };
                if matches!(action, protocol::KeyAction::Down | protocol::KeyAction::Char) {
                    let event = make(NSEventType::KeyDown)?;
                    self.webview.keyDown(&event);
                    for command in commands.iter().flatten() {
                        let selector = objc2::runtime::Sel::register(
                            &std::ffi::CString::new(format!("{command}:")).unwrap(),
                        );
                        if self.webview.respondsToSelector(selector) {
                            let _: *mut AnyObject = unsafe {
                                msg_send![&*self.webview, performSelector: selector, withObject: std::ptr::null::<AnyObject>()]
                            };
                        }
                    }
                }
                if matches!(action, protocol::KeyAction::Up | protocol::KeyAction::Char) {
                    let event = make(NSEventType::KeyUp)?;
                    self.webview.keyUp(&event);
                }
            }
            protocol::Input::Text { text } => {
                let text = NSString::from_str(text);
                let _: () = unsafe { msg_send![&*self.webview, insertText: &*text] };
            }
        }
        Ok(())
    }

    /// Wheel events have no NSEvent constructor, and one made from a CGEvent has no
    /// window, so its `locationInWindow` is its screen location. Placing the CGEvent at the
    /// window point (in CoreGraphics' flipped screen space) lets WebKit hit-test it there.
    pub(super) fn wheel(
        &self,
        location: NSPoint,
        delta_x: f64,
        delta_y: f64,
        mtm: MainThreadMarker,
    ) -> Result<(), &'static str> {
        // Positive DOM deltas scroll down/right; CoreGraphics wheel deltas are the reverse.
        let event = CGEvent::new_scroll_wheel_event2(
            None,
            CGScrollEventUnit::Pixel,
            2,
            (-delta_y).round() as i32,
            (-delta_x).round() as i32,
            0,
        )
        .ok_or("Input event unavailable.")?;
        CGEvent::set_location(
            Some(&event),
            CGPoint::new(location.x, primary_height(mtm) - location.y),
        );
        let event = NSEvent::eventWithCGEvent(&event).ok_or("Input event unavailable.")?;
        if event.window(mtm).is_some() {
            return Err("Input event unavailable.");
        }
        self.webview.scrollWheel(&event);
        Ok(())
    }

    /// WebKit re-reads `isKeyWindow` on the key notifications; the panel itself stays non-key.
    pub(super) fn set_focus_emulation(&self, enabled: bool) {
        let ivars = self.panel.ivars();
        if ivars.focus_emulated.get() == enabled {
            return;
        }
        let really_key = self.panel.really_key();
        ivars.focus_emulated.set(enabled);
        if enabled {
            self.panel.makeFirstResponder(Some(&self.webview));
        }
        if !really_key {
            let name = unsafe {
                if enabled {
                    NSWindowDidBecomeKeyNotification
                } else {
                    NSWindowDidResignKeyNotification
                }
            };
            unsafe {
                NSNotificationCenter::defaultCenter()
                    .postNotificationName_object(name, Some(&*self.panel));
            }
        }
        if enabled {
            self.restore_frame_focus();
        }
    }

    /// WebKit leaves no focused frame when the focused iframe goes away, so a focused
    /// view's document reports `hasFocus()` false until a click; Chromium moves focus
    /// back to the main frame. `window.focus()` does the same here without making the
    /// panel key (the UI delegate has no focus handler). A child frame that still has
    /// focus is its owner `<iframe>` as the active element; `hasFocus()` can read false
    /// then (macOS 15 WebKit, before the window's active state arrives), and moving
    /// focus would take it from that frame.
    pub(super) fn restore_frame_focus(&self) {
        if !self.panel.isKeyWindow() {
            return;
        }
        let mtm = MainThreadMarker::from(&*self.panel);
        let Ok(world) = content_world(Some(frames::FRAME_WORLD), mtm) else { return };
        unsafe {
            self.webview.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(protocol::RESTORE_FRAME_FOCUS),
                None,
                &world,
                None,
            )
        };
    }
}
