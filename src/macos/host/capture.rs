//! Pictures of a page.
use super::*;

/// Captures a viewport rect with `takeSnapshot` and replies with base64 image data,
/// drawn at the exact device-pixel size times `scale`.
pub(super) fn screenshot(
    view: &View,
    command: &Command,
    mtm: MainThreadMarker,
) -> Result<(), &'static str> {
    let zoom = unsafe { view.webview.pageZoom() };
    let shot = protocol::Screenshot::new(command, view.panel.backingScaleFactor() * zoom)?;
    let rect = shot.rect;
    let configuration = unsafe { WKSnapshotConfiguration::new(mtm) };
    unsafe {
        configuration.setRect(NSRect::new(
            NSPoint::new(rect.x * zoom, rect.y * zoom),
            NSSize::new(rect.width * zoom, rect.height * zoom),
        ));
        configuration.setAfterScreenUpdates(true);
    }
    let id = command.id;
    let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        let encoded = match (unsafe { image.as_ref() }, unsafe { error.as_ref() }) {
            (Some(image), None) => {
                encode_image(image, shot.width, shot.height, shot.png, shot.quality / 100.0)
            }
            _ => None,
        };
        match encoded {
            Some(data) => {
                protocol::emit_capture(json!({ "id": id, "ok": true, "result": { "data": data } }))
            }
            None => protocol::failure(id, "capture-failed", "Browser screenshot failed."),
        }
    });
    unsafe {
        view.webview
            .takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completion)
    };
    Ok(())
}

/// Captures the whole viewport at device pixels (backing scale times page zoom) as a PNG
/// data URL, like WebView2's CapturePreview. Main crops the selection from it.
pub(super) fn capture_annotation(
    view: &View,
    id: u64,
    mtm: MainThreadMarker,
) -> Result<(), &'static str> {
    if view.popup {
        return Err("Annotation capture requires a root tab.");
    }
    if view.error.borrow().as_ref().is_some_and(|(code, _)| code == "runtime-crashed") {
        return Err("Browser page crashed.");
    }
    let size = view.webview.bounds().size;
    let scale = view.panel.backingScaleFactor();
    let (width, height) = ((size.width * scale).round(), (size.height * scale).round());
    if !protocol::annotation_preview_size_allowed(width as i64, height as i64) {
        return Err("Annotation preview is too large.");
    }
    let configuration = unsafe { WKSnapshotConfiguration::new(mtm) };
    unsafe { configuration.setAfterScreenUpdates(true) };
    let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        let data_url = match (unsafe { image.as_ref() }, unsafe { error.as_ref() }) {
            (Some(image), None) => encode_image(image, width as usize, height as usize, true, 1.0)
                .and_then(|data| protocol::annotation_data_url(&data)),
            _ => None,
        };
        match data_url {
            Some(data_url) => {
                protocol::emit_capture(json!({ "id": id, "ok": true, "result": data_url }))
            }
            None => protocol::failure(id, "invalid", "Annotation preview capture failed."),
        }
    });
    unsafe {
        view.webview
            .takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completion)
    };
    Ok(())
}

pub(super) fn encode_image(
    image: &NSImage,
    width: usize,
    height: usize,
    png: bool,
    quality: f64,
) -> Option<String> {
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            main_thread().alloc::<NSBitmapImageRep>(), std::ptr::null_mut(), width as isize, height as isize,
            8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    image.drawInRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width as f64, height as f64)));
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let (kind, properties) = if png {
        (NSBitmapImageFileType::PNG, NSDictionary::<NSString, AnyObject>::new())
    } else {
        let factor = NSNumber::new_f64(quality);
        let properties = NSDictionary::from_retained_objects(
            &[unsafe { NSImageCompressionFactor }],
            &[Retained::into_super(Retained::into_super(Retained::into_super(factor)))],
        );
        (NSBitmapImageFileType::JPEG, properties)
    };
    let data = unsafe { rep.representationUsingType_properties(kind, &properties) }?;
    Some(data.base64EncodedStringWithOptions(NSDataBase64EncodingOptions::empty()).to_string())
}
