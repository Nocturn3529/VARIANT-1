use super::{Desktop, File, Selected};
use crate::deck::attachments::MAX_BYTES;
use eframe::egui::{ColorImage, Event, Popup, Ui};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::{io::Cursor, sync::Arc};

const LIMIT: &str = "Choose an image up to 48 megapixels and 16,384 pixels per side.";
const SIZE: &str = "The pasted image is too large. Use a PNG or JPEG file up to 6 MB.";

fn dimensions([w, h]: [usize; 2], pixels: usize) -> Result<(), &'static str> {
    if !(1..=16_384).contains(&w)
        || !(1..=16_384).contains(&h)
        || w * h > 48_000_000
        || w * h != pixels
    {
        return Err(LIMIT);
    }
    Ok(())
}

fn png(image: &ColorImage) -> Result<Vec<u8>, &'static str> {
    let [w, h] = image.resolution();
    dimensions([w, h], image.pixels().len())?;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for pixel in image.pixels() {
        rgba.extend_from_slice(&pixel.to_srgba_unmultiplied());
    }
    let mut data = vec![0; MAX_BYTES];
    let mut writer = Cursor::new(&mut data[..]);
    PngEncoder::new(&mut writer)
        .write_image(&rgba, w as u32, h as u32, ExtendedColorType::Rgba8)
        .map_err(|_| SIZE)?;
    let length = writer.position() as usize;
    data.truncate(length);
    Ok(data)
}

fn names(existing: &[File]) -> Vec<String> {
    let photos = existing.iter().filter(|file| file.chip.image).count();
    let available = 4usize
        .saturating_sub(photos)
        .min(super::MAX_FILES.saturating_sub(existing.len()));
    (1..=super::MAX_FILES)
        .map(|i| {
            if i == 1 {
                "Pasted image.png".into()
            } else {
                format!("Pasted image {i}.png")
            }
        })
        .filter(|name| {
            !existing
                .iter()
                .any(|item| item.chip.name.eq_ignore_ascii_case(name))
        })
        .take(available)
        .collect()
}

fn prepare(images: Vec<Arc<ColorImage>>, available: Vec<String>) -> Selected {
    if images.len() > available.len() {
        return Err("Attach at most eight files, including up to four images.");
    }
    images
        .into_iter()
        .zip(available)
        .map(|(image, name)| File::from_bytes(&name, png(&image)?))
        .collect()
}

fn take(events: &mut Vec<Event>) -> Vec<Arc<ColorImage>> {
    let mut images = Vec::new();
    events.retain(|event| {
        if let Event::PasteImage(image) = event {
            if images.len() <= super::MAX_FILES {
                images.push(image.clone());
            }
            false
        } else {
            true
        }
    });
    images
}

impl Desktop {
    pub(in crate::ui) fn paste_images(&mut self, ui: &Ui, focused: bool) {
        if !focused
            || !ui.is_enabled()
            || Popup::is_any_open(ui.ctx())
            || !self.attachments_allowed()
            || self.attachments.busy()
            || self.deck.deletion.active()
            || self.quit_active()
        {
            return;
        }
        let images = ui.input_mut(|input| take(&mut input.events));
        if !images.is_empty()
            && let Some(tx) = self.attachments.begin(&self.deck)
        {
            let ctx = ui.ctx().clone();
            let available = self
                .deck
                .current()
                .map(|chat| names(chat.files.items()))
                .unwrap_or_default();
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = tx.send(prepare(images, available));
                ctx.request_repaint();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    fn sample() -> ColorImage {
        ColorImage::new([2, 1], vec![Color32::RED, Color32::TRANSPARENT])
    }

    #[test]
    fn takes_image_events_once_and_leaves_pasted_text_for_the_editor() {
        let mut events = vec![
            Event::Paste("keep this".into()),
            Event::PasteImage(Arc::new(sample())),
        ];
        let images = take(&mut events);
        assert_eq!(images.len(), 1);
        assert!(take(&mut events).is_empty());
        assert!(matches!(events.as_slice(),[Event::Paste(text)] if text=="keep this"));
        let items = prepare(images, names(&[])).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].chip.image);
        assert_eq!(items[0].chip.name, "Pasted image.png");
        assert_eq!(names(&items).len(), 3);
        assert_eq!(names(&items)[0], "Pasted image 2.png");
    }

    #[test]
    fn png_roundtrip_preserves_dimensions_color_and_transparency() {
        let bytes = png(&sample()).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.into_vec(), [255, 0, 0, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn mixed_invalid_input_aborts_and_dimension_limits_precede_allocation() {
        for size in [
            [0, 1],
            [usize::MAX, 2],
            [3, 1],
            [16_385, 1],
            [10_000, 10_000],
        ] {
            assert_eq!(dimensions(size, 2), Err(LIMIT));
        }
        assert!(
            prepare(
                vec![
                    Arc::new(sample()),
                    Arc::new(ColorImage::filled([0, 1], Color32::RED))
                ],
                names(&[])
            )
            .is_err()
        );
        let mut events = vec![Event::PasteImage(Arc::new(sample())); 50];
        let images = take(&mut events);
        assert!(events.is_empty());
        assert_eq!(images.len(), super::super::MAX_FILES + 1);
        assert!(prepare(images, names(&[])).is_err());
    }
}
