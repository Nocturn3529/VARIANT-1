#[cfg(test)]
mod tests;

use super::{Chat, Deck, PendingTurn, mentions};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use serde_json::{Value, json};
use std::{
    io::{self, Cursor},
    path::Path,
};
use zeroize::Zeroizing;

pub const MAX_FILES: usize = 8;
pub const MAX_BYTES: usize = 6_000_000;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const INVALID: &str = "Choose a readable, regular file of at most 6 MB.";
const FORMAT: &str = "Choose a PNG, JPEG or UTF-8 text file.";
const SIZE: &str = "Use an image up to 16,384 pixels per side and 48 megapixels.";
const TOTAL: &str = "The attachments are too large. Remove a file or shorten the message.";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone)]
pub struct Chip {
    pub name: String,
    pub image: bool,
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 200
        && !name.contains(['/', '\\'])
        && !matches!(name, "." | "..")
        && !name
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
        && !name.chars().any(|c| {
            c.is_control() || matches!(c,'\u{061c}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

pub(super) fn history(row: &Value) -> Vec<Chip> {
    if row["role"] != "user" {
        return Vec::new();
    }
    super::list(&row["attachments"])
        .take(MAX_FILES)
        .filter_map(|v| {
            let name = v["name"].as_str().filter(|s| valid_name(s))?;
            let image = match v["kind"].as_str()? {
                "image" => true,
                "text" => false,
                _ => return None,
            };
            Some(Chip {
                name: name.into(),
                image,
            })
        })
        .collect()
}

pub struct File {
    pub chip: Chip,
    pub bytes: usize,
    pub thumbnail: Option<Thumbnail>,
    mime: Option<&'static str>,
    body: Zeroizing<String>,
    cost: usize,
}

// The pixels come from the validated attachment, never from reopening a path.
// One texture per prepared file, even for identical basenames in different folders.
pub struct Thumbnail {
    pixels: eframe::egui::ColorImage,
    texture: std::sync::OnceLock<eframe::egui::TextureHandle>,
}

impl Thumbnail {
    fn new(source: &image::DynamicImage) -> Self {
        let image = source.thumbnail(56, 56).into_rgba8();
        Self {
            pixels: eframe::egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            ),
            texture: Default::default(),
        }
    }

    pub fn texture(&self, ctx: &eframe::egui::Context) -> &eframe::egui::TextureHandle {
        self.texture.get_or_init(|| {
            ctx.load_texture(
                "draft attachment",
                self.pixels.clone(),
                eframe::egui::TextureOptions::LINEAR,
            )
        })
    }
}

impl File {
    pub fn kind(&self) -> &'static str {
        match self.mime {
            Some("image/png") => "PNG",
            Some("image/jpeg") => "JPEG",
            _ => "Text",
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(INVALID);
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_name(s))
            .ok_or(INVALID)?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let bytes = crate::workbench::attachment(path, MAX_BYTES as u64).map_err(|_| INVALID)?;
        #[cfg(windows)]
        let bytes = variant1_workbench_files::windows::attachment(path, MAX_BYTES as u64)
            .map_err(|_| "Choose a regular file up to 6 MB on a local drive. Avoid links and linked folders.")?;
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let bytes = {
            use std::io::Read;
            let info = path.symlink_metadata().map_err(|_| INVALID)?;
            if !info.is_file() || info.len() > MAX_BYTES as u64 {
                return Err(INVALID);
            }
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .map_err(|_| INVALID)?
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| INVALID)?;
            if info.len() != bytes.len() as u64 {
                return Err(INVALID);
            }
            bytes
        };
        Self::from_bytes(name, bytes)
    }

    pub fn from_bytes(name: &str, bytes: Vec<u8>) -> Result<Self> {
        Self::prepare(name, &bytes).map(|(file, _)| file)
    }

    pub(crate) fn tab_image(name: &str, bytes: &[u8]) -> Result<(Self, image::DynamicImage)> {
        if bytes.len() > MAX_BYTES || image::guess_format(bytes).ok() != Some(ImageFormat::Png) {
            return Err(FORMAT);
        }
        let (width, height) = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
            .into_dimensions()
            .map_err(|_| FORMAT)?;
        if !(1..=3840).contains(&width) || !(1..=2160).contains(&height) {
            return Err(SIZE);
        }
        let (file, decoded) = Self::prepare(name, bytes)?;
        Ok((file, decoded.ok_or(FORMAT)?))
    }

    fn prepare(name: &str, bytes: &[u8]) -> Result<(Self, Option<image::DynamicImage>)> {
        if !valid_name(name) || bytes.len() > MAX_BYTES {
            return Err(INVALID);
        }
        let mut preview = None;
        let (mime, body, cost) = match image::guess_format(bytes) {
            Ok(kind @ (ImageFormat::Png | ImageFormat::Jpeg)) => {
                let mut reader = ImageReader::with_format(Cursor::new(bytes), kind);
                let mut limits = Limits::default();
                limits.max_image_width = Some(16384);
                limits.max_image_height = Some(16384);
                limits.max_alloc = Some(256 * 1024 * 1024);
                reader.limits(limits);
                let decoder = reader.into_decoder().map_err(|_| FORMAT)?;
                let (width, height) = decoder.dimensions();
                if width == 0
                    || height == 0
                    || u64::from(width) * u64::from(height) > 48_000_000
                    || decoder.total_bytes() > 256 * 1024 * 1024
                {
                    return Err(SIZE);
                }
                preview = Some(image::DynamicImage::from_decoder(decoder).map_err(|_| FORMAT)?);
                let mime = if kind == ImageFormat::Png {
                    "image/png"
                } else {
                    "image/jpeg"
                };
                (Some(mime), STANDARD.encode(bytes), 512)
            }
            Ok(_) => return Err(FORMAT),
            Err(_) => {
                if bytes.len() > 400_000 {
                    return Err(TOTAL);
                }
                let text = std::str::from_utf8(bytes).map_err(|_| FORMAT)?.to_owned();
                if text.trim().is_empty() || text.contains('\0') {
                    return Err("Choose a nonempty UTF-8 text file or a valid image.");
                }
                let cost =
                    format!("\n\n[Attached file: {name}]\n").chars().count() + text.chars().count();
                (None, text, cost)
            }
        };
        Ok((
            Self {
                chip: Chip {
                    name: name.to_owned(),
                    image: mime.is_some(),
                },
                bytes: bytes.len(),
                thumbnail: preview.as_ref().map(Thumbnail::new),
                mime,
                body: Zeroizing::new(body),
                cost,
            },
            preview,
        ))
    }

    fn payload(&self) -> Value {
        if let Some(mime) = self.mime {
            json!({"name":self.chip.name,"kind":"image","mime":mime,"data":self.body.as_str(),"inline_only":true})
        } else {
            json!({"name":self.chip.name,"kind":"text","text":self.body.as_str(),"inline_only":true})
        }
    }
}

#[derive(Default)]
pub struct Files(Vec<File>);

impl Files {
    pub fn items(&self) -> &[File] {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn remove(&mut self, index: usize) {
        self.0.remove(index);
    }
    pub fn add(&mut self, files: Vec<File>) -> Result<()> {
        if files.is_empty() || files.len() + self.0.len() > MAX_FILES {
            return Err("Attach up to eight files at a time.");
        }
        let mut seen = std::collections::HashSet::new();
        let (mut images, mut cost, mut bytes) = (0, 0, 0);
        for f in self.0.iter().chain(&files) {
            if !seen.insert(f.chip.name.to_lowercase()) {
                return Err(
                    "An attachment already has that name. Remove it or rename the other file.",
                );
            }
            images += usize::from(f.chip.image);
            cost += f.cost;
            bytes += f.body.len();
        }
        if images > 4 {
            return Err("Attach up to four images per message.");
        }
        if cost > 100_000 {
            return Err(
                "Use at most 100,000 characters across files, including names and image labels.",
            );
        }
        if bytes >= MAX_MESSAGE {
            return Err(TOTAL);
        }
        self.0.extend(files);
        Ok(())
    }

    pub(super) fn take_for_send(&mut self, cmd: &mut Value) -> Result<Self> {
        if self.is_empty() {
            if cmd.get("references").is_some()
                && serde_json::to_writer(Budget(MAX_MESSAGE), cmd).is_err()
            {
                return Err(TOTAL);
            }
            return Ok(Self::default());
        }
        let text = cmd["text"].as_str().unwrap_or_default();
        if text.split_whitespace().next().is_some_and(|s| {
            s.eq_ignore_ascii_case("/system-status") || s.eq_ignore_ascii_case("/remember")
        }) {
            return Err("Remove attachments before sending a local command.");
        }
        cmd["attachments"] = Value::Array(self.0.iter().map(File::payload).collect());
        if serde_json::to_writer(Budget(MAX_MESSAGE), cmd).is_err() {
            return Err(TOTAL);
        }
        Ok(std::mem::take(self))
    }
}

struct Budget(usize);
impl io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(buf.len())
            .ok_or_else(|| io::Error::other(TOTAL))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Keep the original snapshots, never paths to re-read on a later retry. One
// in-flight send at a time reserves its slot before leaving the composer.
#[derive(Default)]
pub(crate) struct HeldDrafts {
    entries: std::collections::VecDeque<Held>,
    pub(crate) reviewing: bool,
}

pub(crate) struct Held {
    pub(crate) text: String,
    pub(crate) files: Files,
    pub(crate) mentions: mentions::Draft,
}

impl HeldDrafts {
    pub(super) fn full(&self) -> bool {
        self.entries.len() >= 3
    }

    pub(super) fn hold(&mut self, mut turn: PendingTurn) {
        turn.mentions.invalidate();
        self.reviewing = false;
        self.entries.push_back(Held {
            text: turn.text,
            files: turn.files,
            mentions: turn.mentions,
        });
    }

    pub(crate) fn first(&self) -> Option<&Held> {
        self.entries.front()
    }

    pub(crate) fn count(&self) -> usize {
        self.entries.len()
    }
}

impl Chat {
    pub(crate) fn has_draft(&self) -> bool {
        !self.draft.is_empty() || !self.files.is_empty() || !self.mentions.is_empty()
    }

    pub(crate) fn has_rejected(&self) -> bool {
        self.rejected.first().is_some()
    }

    pub(crate) fn take_rejected(&mut self, from: &mut Self) {
        self.rejected.reviewing = false;
        self.rejected.entries.append(&mut from.rejected.entries);
        from.rejected.reviewing = false;
        for saved in &mut self.rejected.entries {
            saved.mentions.invalidate();
        }
    }

    pub(crate) fn resolve_held(&mut self, restore: bool) {
        if !self.rejected.reviewing || self.pending.is_some() || !self.controls_idle() {
            return;
        }
        self.rejected.reviewing = false;
        let Some(mut saved) = self.rejected.entries.pop_front() else {
            return;
        };
        if restore {
            // A project or connection may have changed even while this draft
            // stayed in the same chat. Never restore authority to old references.
            saved.mentions.invalidate();
            std::mem::swap(&mut self.draft, &mut saved.text);
            std::mem::swap(&mut self.files, &mut saved.files);
            std::mem::swap(&mut self.mentions, &mut saved.mentions);
            self.goals.draft_edited();
            if !saved.text.is_empty() || !saved.files.is_empty() || !saved.mentions.is_empty() {
                self.rejected.entries.push_back(saved);
            }
        }
    }

    pub fn has_input(&self) -> bool {
        if !self.mentions.is_empty() {
            return self.inline_attachments
                && self.draft_mentions
                && !self.mentions.stale()
                && self.pending.is_none();
        }
        if self.files.is_empty() {
            !self.draft.trim().is_empty()
        } else {
            self.inline_attachments && self.pending.is_none()
        }
    }
}

impl Deck {
    pub fn can_attach(&self) -> bool {
        self.ready()
            && self.recovery.status().is_none()
            && !self.questions.pending(&self.active)
            && self.current().is_some_and(|chat| {
                chat.inline_attachments && chat.pending.is_none() && chat.controls_idle()
            })
    }
}
