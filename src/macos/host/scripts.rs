//! The scripts every page starts with, and what they report.
use super::*;

define_class!(
    /// Receives the frame tracking script's reports for every view. It is registered for
    /// the frame world only, so page scripts cannot post to it; the view is resolved from
    /// the message's web view (popups share their opener's content controller).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SkiffBrowserFrameMessages"]
    pub(super) struct FrameMessages;

    unsafe impl NSObjectProtocol for FrameMessages {}

    unsafe impl WKScriptMessageHandler for FrameMessages {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            frame_message(message);
        }
    }
);

pub(super) fn frame_message(message: &WKScriptMessage) {
    let Some(webview) = (unsafe { message.webView() }) else { return };
    let view = VIEWS.with(|views| {
        views.borrow().values().find(|view| std::ptr::eq(&*view.webview, &*webview)).cloned()
    });
    let Some(view) = view.filter(|view| !view.closed.get()) else { return };
    let body = unsafe { message.body() };
    let Some(body) = body.downcast_ref::<NSString>().map(|body| body.to_string()) else { return };
    if body == protocol::PRINT_MESSAGE {
        // A page that asks while nobody can answer gets nothing, as with its dialogs.
        let _ = view.print();
        return;
    }
    let Some(parsed) = frames::frame_message(&body) else { return };
    let info = unsafe { message.frameInfo() };
    let events = {
        let mut tracker = view.frames.borrow_mut();
        match parsed {
            FrameMessage::Document { token, url, origin, name, .. } => {
                let main = unsafe { info.isMainFrame() };
                tracker.document(&token, info, &url, &origin, &name, main)
            }
            FrameMessage::Child { token, child, owner } => tracker.link(&token, &child, owner),
            FrameMessage::Gone { token } => tracker.gone(&token),
        }
    };
    let detached = events.iter().any(|event| matches!(event, FrameEvent::Detached { .. }));
    for event in events {
        protocol::emit(event.to_json(&view.id));
    }
    if detached {
        view.restore_frame_focus();
    }
}

thread_local! {
    static FRAME_MESSAGES: OnceCell<Retained<FrameMessages>> = const { OnceCell::new() };
}

pub(super) fn add_script(
    configuration: &WKWebViewConfiguration,
    source: &str,
    world: &WKContentWorld,
    mtm: MainThreadMarker,
) {
    unsafe {
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            WKUserScript::alloc(mtm),
            &NSString::from_str(source),
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
            world,
        );
        configuration.userContentController().addUserScript(&script);
    }
}

/// WebKit never answers a geolocation request in this helper (the permission it would need
/// is private API), so pages would wait forever; fail it like Chromium's denial instead.
/// Popups inherit the script from WebKit's copy of the configuration.
pub(super) fn deny_geolocation(configuration: &WKWebViewConfiguration, mtm: MainThreadMarker) {
    let page = unsafe { WKContentWorld::pageWorld(mtm) };
    add_script(configuration, protocol::GEOLOCATION_SCRIPT, &page, mtm);
}

/// How the tracking script reaches the helper.
pub(super) const FRAME_POST: &str = "window.webkit.messageHandlers.skiffFrames.postMessage";

/// Adds frame tracking to a tab's configuration; popups inherit it from WebKit's copy.
pub(super) fn track_frames(configuration: &WKWebViewConfiguration, mtm: MainThreadMarker) {
    let handler = FRAME_MESSAGES.with(|cell| {
        cell.get_or_init(|| unsafe { msg_send![FrameMessages::alloc(mtm), init] }).clone()
    });
    let world = content_world(Some(frames::FRAME_WORLD), mtm).expect("frame world name is valid");
    let page = unsafe { WKContentWorld::pageWorld(mtm) };
    add_script(configuration, &frames::script(FRAME_POST), &world, mtm);
    add_script(configuration, protocol::PRINT_WORLD_SCRIPT, &world, mtm);
    add_script(configuration, protocol::PRINT_PAGE_SCRIPT, &page, mtm);
    unsafe {
        let controller = configuration.userContentController();
        controller.addScriptMessageHandler_contentWorld_name(
            ProtocolObject::from_ref(&*handler),
            &world,
            &NSString::from_str(frames::FRAME_HANDLER),
        );
    }
}
