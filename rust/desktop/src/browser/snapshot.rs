use super::{Tab, failure, field};
use base64::{Engine, engine::general_purpose::STANDARD};
use block2::RcBlock;
use eframe::egui::Context;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
use objc2_foundation::{NSDictionary, NSError, NSNumber};
use objc2_web_kit::WKSnapshotConfiguration;
use serde_json::{Value, json};
use std::{cell::OnceCell, rc::Rc};
use wry::WebViewExtMacOS;

const MAX_BYTES: usize = crate::deck::attachments::MAX_BYTES;
const MAX_WIDTH: u32 = 3840;
const MAX_HEIGHT: u32 = 2160;

pub(crate) type PendingImage = Rc<OnceCell<Option<Vec<u8>>>>;

pub(super) struct Capture {
    document: u64,
    url: String,
    size: (u32, u32),
    output: PendingImage,
}

fn encode(image: &NSImage) -> Option<Vec<u8>> {
    let raster =
        unsafe { image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None)? };
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &raster);
    if !(1..=MAX_WIDTH as isize).contains(&bitmap.pixelsWide())
        || !(1..=MAX_HEIGHT as isize).contains(&bitmap.pixelsHigh())
    {
        return None;
    }
    let data = unsafe {
        bitmap
            .representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())?
    };
    (data.length() <= MAX_BYTES).then(|| data.to_vec())
}

fn stale() -> Value {
    failure("STALE_DOCUMENT", "The page changed during capture.")
}

fn finish(capture: &Capture, mut target: Value, size: (u32, u32)) -> Option<Value> {
    if target["loading"] != false
        || target["document_epoch"] != capture.document
        || target["url"] != capture.url
    {
        return Some(stale());
    }
    if capture.size != size {
        return Some(failure(
            "VIEWPORT_CHANGED",
            "The browser resized during capture.",
        ));
    }
    let Some(bytes) = capture.output.get()? else {
        return Some(failure("CAPTURE_FAILED", "Could not capture this page."));
    };
    let Ok((width, height)) =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png)
            .into_dimensions()
    else {
        return Some(failure(
            "CAPTURE_FAILED",
            "The page did not return a PNG image.",
        ));
    };
    let shown = target["shown"] == true;
    let viewport = json!({"width":size.0,"height":size.1,
        "device_scale_factor":width as f64 / size.0 as f64,
        "visible_width":if shown {size.0} else {0}, "visible_height":if shown {size.1} else {0},
        "mode":"auto"});
    target["viewport"] = viewport.clone();
    let mut receipt = json!({"ok":true, "tab_id":target["tab_id"], "owner_chat_id":target["owner_chat_id"],
        "title":target["title"],"url":target["url"], "state":target, "viewport":viewport,
        "media_type":"image/png", "image_width":width,"image_height":height});
    receipt["image"] = Value::String(STANDARD.encode(bytes));
    Some(receipt)
}

pub(super) fn poll(
    pending: &mut Option<Capture>,
    tab: &Tab,
    command: &Value,
    target: Value,
    ctx: &Context,
) -> Option<Value> {
    let Some(view) = &tab.view else {
        return Some(failure(
            "GUEST_NOT_READY",
            "Open this page before capturing it.",
        ));
    };
    if view.url().as_deref().ok() != target["url"].as_str()
        || ["document_epoch", "expected_document_epoch"]
            .iter()
            .any(|key| {
                command
                    .get(*key)
                    .is_some_and(|v| !v.is_null() && v != &target["document_epoch"])
            })
    {
        return Some(stale());
    }
    let native = view.webview();
    let bounds = native.bounds().size;
    let size = (bounds.width.round() as u32, bounds.height.round() as u32);
    if size.0 == 0 || size.1 == 0 {
        return Some(failure("CAPTURE_UNAVAILABLE", "This page has no viewport."));
    }
    if let Some(capture) = pending {
        return finish(capture, target, size);
    }
    *pending = Some(Capture {
        document: tab.document.get(),
        url: field(&target, "url").to_owned(),
        size,
        output: request(view, ctx),
    });
    None
}

pub(in crate::browser) fn request(view: &wry::WebView, ctx: &Context) -> PendingImage {
    let native = view.webview();
    let bounds = native.bounds().size;
    let output = Rc::new(OnceCell::new());
    let weak = Rc::downgrade(&output);
    let repaint = ctx.clone();
    let callback = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        if let Some(output) = weak.upgrade() {
            let bytes = if error.is_null() {
                unsafe { image.as_ref() }.and_then(encode)
            } else {
                None
            };
            let _ = output.set(bytes);
            repaint.request_repaint();
        }
    });
    let main = MainThreadMarker::new().expect("WebKit snapshots run on the app thread");
    let configuration = unsafe { WKSnapshotConfiguration::new(main) };
    let scale = ctx.pixels_per_point().max(1.) as f64;
    let factor =
        (f64::from(MAX_WIDTH) / bounds.width).min(f64::from(MAX_HEIGHT) / bounds.height) / scale;
    unsafe {
        if factor < 1. {
            configuration.setSnapshotWidth(Some(&NSNumber::numberWithDouble(
                (bounds.width * factor).floor().max(1.),
            )));
        }
        native.takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &callback);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    fn pending() -> (Capture, Value) {
        let url = "https://example.invalid/private";
        let capture = Capture {
            document: 4,
            url: url.into(),
            size: (2, 1),
            output: Rc::default(),
        };
        let target = json!({"tab_id":"tab","owner_chat_id":"a","document_epoch":4,"loading":false,"url":url,"shown":false});
        (capture, target)
    }

    #[test]
    fn only_unchanged_targets_receive_pixels() {
        let (capture, target) = pending();
        assert!(finish(&capture, target.clone(), (2, 1)).is_none());
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&[125; 4 * 2 * 3], 4, 2, ExtendedColorType::Rgb8)
            .unwrap();
        capture.output.set(Some(png.clone())).unwrap();
        let ok = finish(&capture, target.clone(), (2, 1)).unwrap();
        assert_eq!(ok["image_width"], 4);
        assert_eq!(ok["image_height"], 2);
        assert_eq!(ok["image"], STANDARD.encode(png));
        assert_eq!(ok["state"]["viewport"], ok["viewport"]);
        assert_eq!(ok["viewport"]["device_scale_factor"], 2.0);
        assert_eq!(ok["viewport"]["visible_width"], 0);
        assert_eq!(ok["state"]["owner_chat_id"], "a");
        for (key, value) in [
            ("document_epoch", json!(5)),
            ("loading", json!(true)),
            ("url", json!("https://example.invalid/changed")),
        ] {
            let mut other = target.clone();
            other[key] = value;
            let error = finish(&capture, other, (2, 1)).unwrap();
            assert_eq!(error["code"], "STALE_DOCUMENT");
            assert!(error.get("image").is_none());
            assert!(!error.to_string().contains("example.invalid"));
        }
        let resized = finish(&capture, target, (3, 1)).unwrap();
        assert_eq!(resized["code"], "VIEWPORT_CHANGED");
        assert!(resized.get("image").is_none());
    }

    #[test]
    fn missing_or_invalid_native_pixels_are_not_sent() {
        for data in [None, Some(vec![]), Some(b"not an image".to_vec())] {
            let (capture, target) = pending();
            capture.output.set(data).unwrap();
            let error = finish(&capture, target, (2, 1)).unwrap();
            assert_eq!(error["code"], "CAPTURE_FAILED");
            assert!(error.get("image").is_none());
        }
    }
}
