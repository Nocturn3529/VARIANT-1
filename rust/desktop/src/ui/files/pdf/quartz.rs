use eframe::egui::ColorImage;
use std::{
    ffi::c_void,
    ptr::{NonNull, null_mut},
};

type Ref = *mut c_void;
type Check<T> = Result<T, &'static str>;
const INVALID: &str = "Could not render this PDF page.";

#[repr(C)]
#[derive(Clone, Copy)]
struct Bounds {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[repr(C)]
struct Transform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDataProviderCreateWithData(
        info: Ref,
        bytes: *const u8,
        size: usize,
        release: Option<unsafe extern "C" fn(Ref, *const u8, usize)>,
    ) -> Ref;
    fn CGDataProviderRelease(provider: Ref);
    fn CGPDFDocumentCreateWithProvider(provider: Ref) -> Ref;
    fn CGPDFDocumentRelease(document: Ref);
    fn CGPDFDocumentIsUnlocked(document: Ref) -> bool;
    fn CGPDFDocumentGetNumberOfPages(document: Ref) -> usize;
    fn CGPDFDocumentGetPage(document: Ref, index: usize) -> Ref;
    fn CGPDFPageGetBoxRect(page: Ref, which: i32) -> Bounds;
    fn CGPDFPageGetRotationAngle(page: Ref) -> i32;
    fn CGPDFPageGetDrawingTransform(
        page: Ref,
        which: i32,
        bounds: Bounds,
        rotate: i32,
        keep_aspect: bool,
    ) -> Transform;
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGColorSpaceRelease(space: Ref);
    fn CGBitmapContextCreate(
        data: Ref,
        width: usize,
        height: usize,
        bpc: usize,
        stride: usize,
        space: Ref,
        flags: u32,
    ) -> Ref;
    fn CGContextConcatCTM(ctx: Ref, t: Transform);
    fn CGContextDrawPDFPage(ctx: Ref, page: Ref);
    fn CGContextRelease(ctx: Ref);
}

struct Handle(NonNull<c_void>, unsafe extern "C" fn(Ref));
impl Handle {
    fn new(ptr: Ref, release: unsafe extern "C" fn(Ref)) -> Check<Self> {
        Ok(Self(NonNull::new(ptr).ok_or(INVALID)?, release))
    }
    fn ptr(&self) -> Ref {
        self.0.as_ptr()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // Each Create above is wrapped once, never for borrowed pages.
        unsafe { (self.1)(self.ptr()) }
    }
}

pub(super) struct Document<'a> {
    handle: Handle,
    _provider: Handle,
    _source: &'a [u8],
    pages: usize,
}
pub(super) struct Page {
    pub image: ColorImage,
    pub pages: usize,
}

impl<'a> Document<'a> {
    pub fn open(data: &'a [u8]) -> Check<Self> {
        if !data.starts_with(b"%PDF-") {
            return Err("This file isn’t a PDF.");
        }
        // The source borrow and provider outlive the document. The provider
        // reads only this immutable memory and has no URL resolver.
        unsafe {
            let provider = Handle::new(
                CGDataProviderCreateWithData(null_mut(), data.as_ptr(), data.len(), None),
                CGDataProviderRelease,
            )?;
            let doc = Handle::new(
                CGPDFDocumentCreateWithProvider(provider.ptr()),
                CGPDFDocumentRelease,
            )?;
            if !CGPDFDocumentIsUnlocked(doc.ptr()) {
                return Err("This PDF requires a password.");
            }
            let pages = CGPDFDocumentGetNumberOfPages(doc.ptr());
            if !(1..=10000).contains(&pages) {
                return Err("Choose a PDF with 1 to 10,000 pages.");
            }
            Ok(Self {
                handle: doc,
                _provider: provider,
                _source: data,
                pages,
            })
        }
    }

    pub fn render(&self, index: usize) -> Check<Page> {
        if index == 0 || index > self.pages {
            return Err(INVALID);
        }
        const CROP: i32 = 1;
        // All CoreGraphics handles and the page stay on the worker. Render
        // a single opaque white-backed RGBA surface, at most 2048² pixels.
        unsafe {
            let page = NonNull::new(CGPDFDocumentGetPage(self.handle.ptr(), index))
                .ok_or(INVALID)?
                .as_ptr();
            let crop = CGPDFPageGetBoxRect(page, CROP);
            if ![crop.x, crop.y, crop.w, crop.h]
                .into_iter()
                .all(f64::is_finite)
                || !(1.0..=100000.).contains(&crop.w)
                || !(1.0..=100000.).contains(&crop.h)
            {
                return Err(INVALID);
            }
            let scale = (2048.0 / crop.w.max(crop.h)).min(3.);
            let (mut width, mut height) = (
                (scale * crop.w).round() as usize,
                (scale * crop.h).round() as usize,
            );
            if CGPDFPageGetRotationAngle(page).rem_euclid(180) == 90 {
                std::mem::swap(&mut width, &mut height);
            }
            if width == 0 || height == 0 {
                return Err(INVALID);
            }
            let target = Bounds {
                x: 0.,
                y: 0.,
                w: width as f64,
                h: height as f64,
            };
            let transform = CGPDFPageGetDrawingTransform(page, CROP, target, 0, true);
            let mut raw = vec![255u8; width * height * 4];
            let rgb = Handle::new(CGColorSpaceCreateDeviceRGB(), CGColorSpaceRelease)?;
            // kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big
            let bitmap = Handle::new(
                CGBitmapContextCreate(
                    raw.as_mut_ptr().cast(),
                    width,
                    height,
                    8,
                    width * 4,
                    rgb.ptr(),
                    1 | 0x4000,
                ),
                CGContextRelease,
            )?;
            CGContextConcatCTM(bitmap.ptr(), transform);
            CGContextDrawPDFPage(bitmap.ptr(), page);
            drop(bitmap);
            Ok(Page {
                pages: self.pages,
                image: ColorImage::from_rgba_premultiplied([width, height], &raw),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_two_in_memory_pages_and_refuses_out_of_range() {
        assert!(Document::open(b"not-a-document").is_err());
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = String::from("xref\n0 5\n0000000000 65535 f \n");
        for (i, obj) in [
            "/Type /Catalog /Pages 2 0 R",
            "/Type /Pages /Count 2 /Kids [3 0 R 4 0 R]",
            "/Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << >>",
            "/Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >>",
        ]
        .iter()
        .enumerate()
        {
            offsets.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n<< {obj} >>\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "{offsets}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        let doc = Document::open(pdf.as_bytes()).unwrap();
        let first = doc.render(1).unwrap();
        assert_eq!(first.pages, 2);
        assert_eq!(first.image.resolution(), [300, 600]);
        assert_eq!(doc.render(2).unwrap().image.resolution(), [600, 300]);
        assert!(doc.render(3).is_err() && doc.render(0).is_err());
    }
}
