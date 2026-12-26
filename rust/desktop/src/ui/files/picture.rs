use crate::{
    art::{MUTED, SOFT_LINE},
    deck::attachments::MAX_BYTES,
    widgets::sub,
};
use ::image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, Limits,
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
};
use eframe::egui::{self, emath::GuiRounding as _, scroll_area::ScrollSource, *};
use std::io::Cursor;

const SIDE: u32 = 8192;
const PIXELS: u64 = 16_777_216;
const ALLOCATION: u64 = 128 * 1024 * 1024;
const SIZE: &str = "Image previews support up to 8,192 pixels per side and 16 megapixels.";
const ANIMATED: &str = "Animated PNG previews aren’t supported.";
const UNIT: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));

pub(super) struct Picture {
    size: [usize; 2],
    pixels: ColorImage,
    textures: Vec<(Rect, TextureHandle)>,
    actual: bool,
}

fn failure(error: ImageError) -> &'static str {
    match error {
        ImageError::Limits(_) => SIZE,
        _ => "Couldn’t read this image.",
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Picture, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err("This image is too large to preview.");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(SIDE);
    limits.max_image_height = Some(SIDE);
    limits.max_alloc = Some(ALLOCATION);
    let cursor = Cursor::new(bytes);
    match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => {
            let decoder = PngDecoder::with_limits(cursor, limits).map_err(failure)?;
            if decoder.is_apng().map_err(failure)? {
                return Err(ANIMATED);
            }
            render_pixels(decoder)
        }
        Ok(ImageFormat::Jpeg) => {
            let mut decoder = JpegDecoder::new(cursor).map_err(failure)?;
            decoder.set_limits(limits).map_err(failure)?;
            render_pixels(decoder)
        }
        Ok(ImageFormat::Bmp) => {
            let mut decoder = image::codecs::bmp::BmpDecoder::new(cursor).map_err(failure)?;
            decoder.set_limits(limits).map_err(failure)?;
            render_pixels(decoder)
        }
        Ok(ImageFormat::Ico) => {
            let mut decoder = image::codecs::ico::IcoDecoder::new(cursor).map_err(failure)?;
            decoder.set_limits(limits).map_err(failure)?;
            render_pixels(decoder)
        }
        _ => Err("Image previews support PNG, JPEG, BMP and ICO files."),
    }
}

fn render_pixels(mut decoder: impl ImageDecoder) -> Result<Picture, &'static str> {
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > PIXELS
        || decoder.total_bytes() > ALLOCATION
    {
        return Err(SIZE);
    }
    let orientation = decoder.orientation().map_err(failure)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(failure)?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(Picture {
        size,
        pixels: ColorImage::from_rgba_unmultiplied(size, &rgba),
        textures: Vec::new(),
        actual: false,
    })
}

fn display_size(pixels: Vec2, stage: Vec2, density: f32, actual: bool) -> Vec2 {
    let native = pixels / density;
    if actual {
        return native;
    }
    (native * (stage.x / native.x).min(stage.y / native.y).min(1.)).max(Vec2::splat(1. / density))
}

impl Picture {
    fn upload(&mut self, ui: &egui::Ui) {
        if !self.textures.is_empty() {
            return;
        }
        let [w, h] = self.size;
        let side = ui.input(|i| i.max_texture_side);
        if side == 0 {
            return;
        }
        let pixels = std::mem::take(&mut self.pixels);
        let load = |tile| {
            ui.ctx()
                .load_texture("File preview", tile, TextureOptions::LINEAR)
        };
        if w.max(h) <= side {
            self.textures.push((UNIT, load(pixels)));
            return;
        }
        let ratio = |x: usize, y: usize| pos2(x as f32 / w as f32, y as f32 / h as f32);
        for y in (0..h).step_by(side) {
            for x in (0..w).step_by(side) {
                let dx = side.min(w - x);
                let dy = side.min(h - y);
                let part = Rect::from_min_max(ratio(x, y), ratio(x + dx, y + dy));
                let tile = pixels.region_by_pixels([x, y], [dx, dy]);
                self.textures.push((part, load(tile)));
            }
        }
    }

    fn paint(&self, ui: &Ui, bounds: Rect) {
        for (part, texture) in &self.textures {
            let rect = Rect::from_min_max(
                bounds.lerp_inside(part.min.to_vec2()),
                bounds.lerp_inside(part.max.to_vec2()),
            )
            .round_to_pixels(ui.pixels_per_point());
            if ui.is_rect_visible(rect) {
                ui.painter().image(texture.id(), rect, UNIT, Color32::WHITE);
            }
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, picture: &mut Picture) {
    let area = ui.available_rect_before_wrap();
    if !area.is_positive() || !ui.is_rect_visible(area) {
        return;
    }
    ui.allocate_space(area.size());
    let [w, h] = picture.size;
    let bar = Rect::from_min_size(area.min, vec2(area.width(), 30.));
    let was_actual = picture.actual;
    let mut tools = sub(ui, bar.shrink2(vec2(3., 0.)), "picture tools");
    tools.horizontal_centered(|ui| {
        ui.spacing_mut().button_padding = vec2(5., 3.);
        ui.spacing_mut().item_spacing.x = 2.;
        ui.selectable_value(&mut picture.actual, false, RichText::new("Fit").size(11.))
            .on_hover_text("Fit the image inside the preview");
        ui.selectable_value(&mut picture.actual, true, RichText::new("Actual").size(11.))
            .on_hover_text("One image pixel per display pixel. Drag or scroll to pan.");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let dims = if area.width() < 190. {
                format!("{w}×{h}")
            } else {
                format!("{w} × {h} px")
            };
            ui.add(Label::new(RichText::new(dims).color(MUTED).monospace().size(10.5)).truncate())
                .on_hover_text(format!("{w} × {h} pixels"));
        });
    });
    let stage = Rect::from_min_max(bar.left_bottom(), area.max);
    if !stage.is_positive() || !ui.is_rect_visible(stage) {
        return;
    }
    let mut body = sub(ui, stage, "picture stage");
    body.painter()
        .rect_filled(stage, 0., Color32::from_gray(17));
    ui.painter()
        .hline(bar.x_range(), bar.bottom() - 0.5, (1., SOFT_LINE));
    picture.upload(&body);
    let size = display_size(
        vec2(w as f32, h as f32),
        stage.size(),
        ui.pixels_per_point(),
        picture.actual,
    );
    if !picture.actual || (size.x <= stage.width() && size.y <= stage.height()) {
        picture.paint(&body, Rect::from_center_size(stage.center(), size));
        return;
    }
    let Some((_, first)) = picture.textures.first() else {
        return;
    };
    let mut scroll = ScrollArea::both()
        .id_salt(("picture", first.id()))
        .auto_shrink([false, false])
        .min_scrolled_height(0.)
        .scroll_source(ScrollSource::ALL);
    if !was_actual {
        scroll = scroll.scroll_offset((size - stage.size()).max(Vec2::ZERO) * 0.5);
    }
    scroll.show_viewport(&mut body, |ui, viewport| {
        let (_, bounds) = ui.allocate_space(size.max(viewport.size()));
        picture.paint(ui, Rect::from_center_size(bounds.center(), size));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::image::{
        ExtendedColorType, ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };

    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[255, 0, 0, 128], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    #[test]
    fn decodes_still_images_without_a_display() {
        let picture = decode(&png()).unwrap();
        assert_eq!(picture.size, [1, 1]);
        assert_eq!(picture.pixels.pixels()[0].a(), 128);
        assert!(picture.textures.is_empty() && !picture.actual);
        let mut bytes = Vec::new();
        JpegEncoder::new(&mut bytes)
            .encode(&[50; 6], 2, 1, ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!(decode(&bytes).unwrap().size, [2, 1]);

        for format in [ImageFormat::Ico, ImageFormat::Bmp] {
            let mut encoded = Cursor::new(Vec::new());
            DynamicImage::new_rgba8(16, 16)
                .write_to(&mut encoded, format)
                .unwrap();
            let picture = decode(encoded.get_ref()).unwrap();
            assert_eq!(picture.size, [16, 16]);
            assert!(picture.textures.is_empty());
        }
    }

    #[test]
    fn rejects_animation_bad_input_and_oversized_headers() {
        let mut bytes = png();
        assert!(decode(&bytes[..20]).is_err());
        assert!(decode(b"GIF89a").is_err());
        let animation = b"\0\0\0\x08acTL\0\0\0\x01\0\0\0\0\xb4\x2d\xe9\xa0";
        bytes.splice(33..33, animation.iter().copied());
        assert!(matches!(decode(&bytes), Err(ANIMATED)));

        let mut wide = Vec::new();
        PngEncoder::new(&mut wide)
            .write_image(&[0; SIDE as usize + 1], SIDE + 1, 1, ExtendedColorType::L8)
            .unwrap();
        assert!(matches!(decode(&wide), Err(SIZE)));
    }

    #[test]
    fn fit_preserves_aspect_and_actual_tracks_display_density() {
        let pane = vec2(160., 120.);
        let wide = vec2(1024., 512.);
        assert_eq!(display_size(wide, pane, 2., false), vec2(160., 80.));
        assert_eq!(
            display_size(vec2(512., 1024.), pane, 1., false),
            vec2(60., 120.)
        );
        assert_eq!(display_size(wide, pane, 2., true), vec2(512., 256.));
        assert_eq!(display_size(wide, pane, 1., true), wide);
        assert_eq!(display_size(vec2(16., 12.), pane, 2., false), vec2(8., 6.));
    }
}
