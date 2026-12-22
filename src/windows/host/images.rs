//! Pictures of a page: its annotation capture and its site icon.
use super::*;

impl View {
    pub(super) fn capture_annotation(self: &Rc<Self>, id: u64) -> Result<()> {
        if self.popup {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let mut bounds = RECT::default();
        unsafe { self.controller.Bounds(&mut bounds)? };
        let width = i64::from(bounds.right) - i64::from(bounds.left);
        let height = i64::from(bounds.bottom) - i64::from(bounds.top);
        if !protocol::annotation_preview_size_allowed(width, height) {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true)? };
        let captured = stream.clone();
        let weak = Rc::downgrade(self);
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            if weak.upgrade().is_none_or(|view| view.closed.get()) {
                protocol::failure(id, "not-found", "Browser tab closed during annotation capture.");
            } else if let Err(error) = result {
                protocol::failure(id, "invalid", error);
            } else {
                let png = unsafe { captured.Seek(0, STREAM_SEEK_SET, None) }
                    .and_then(|_| read_png_stream(&captured, protocol::MAX_ANNOTATION_PNG_BYTES));
                match png {
                    Ok(png) => match protocol::annotation_data_url(&png) {
                        Some(data_url) => protocol::emit_capture(
                            json!({ "id": id, "ok": true, "result": data_url }),
                        ),
                        None => protocol::failure(
                            id,
                            "invalid",
                            "Annotation preview is not a bounded PNG.",
                        ),
                    },
                    Err(error) => protocol::failure(id, "invalid", error),
                }
            }
            Ok(())
        }));
        unsafe {
            self.webview.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        }
    }

    pub(super) fn clear_favicon(&self) {
        self.favicon_generation.set(self.favicon_generation.get() + 1);
        *self.favicon.borrow_mut() = None;
    }

    /// Tabs only: popups have no tab header. Runtimes without ICoreWebView2_15 keep the default icon.
    pub(super) fn request_favicon(self: &Rc<Self>) -> Result<()> {
        if self.closed.get() || self.popup {
            return Ok(());
        }
        let Ok(webview) = self.webview.cast::<ICoreWebView2_15>() else {
            return Ok(());
        };
        let generation = self.favicon_generation.get() + 1;
        self.favicon_generation.set(generation);
        let mut uri = PWSTR::null();
        unsafe { webview.FaviconUri(&mut uri)? };
        if CoTaskMemPWSTR::from(uri).to_string().is_empty() {
            self.set_favicon(None);
            return Ok(());
        }
        let weak = Rc::downgrade(self);
        unsafe {
            webview.GetFavicon(
                COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
                &GetFaviconCompletedHandler::create(Box::new(move |result, stream| {
                    let Some(view) = weak.upgrade() else {
                        return Ok(());
                    };
                    if view.closed.get() || view.favicon_generation.get() != generation {
                        return Ok(());
                    }
                    let icon = result
                        .ok()
                        .and(stream)
                        .and_then(|stream| read_favicon(&stream))
                        .and_then(|png| protocol::favicon_data_url(&png));
                    view.set_favicon(icon);
                    Ok(())
                })),
            )
        }
    }

    pub(super) fn set_favicon(&self, icon: Option<String>) {
        if *self.favicon.borrow() != icon {
            *self.favicon.borrow_mut() = icon;
            self.push();
        }
    }
}

/// Reads at most one byte past the limit so oversized icons are rejected, not truncated.
pub(super) fn read_favicon(stream: &IStream) -> Option<Vec<u8>> {
    read_png_stream(stream, protocol::MAX_FAVICON_BYTES).ok()
}

pub(super) fn read_png_stream(stream: &IStream, limit: usize) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let mut read = 0u32;
        let length = buffer.len().min(limit - png.len() + 1);
        let status =
            unsafe { stream.Read(buffer.as_mut_ptr().cast(), length as u32, Some(&mut read)) };
        status.ok()?;
        if read == 0 {
            return Ok(png);
        }
        png.extend_from_slice(&buffer[..read as usize]);
        if png.len() > limit {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
    }
}
