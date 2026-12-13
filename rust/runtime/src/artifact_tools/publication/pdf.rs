mod embedded;

use super::{
    fonts,
    text::{blocks, image, list, text},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use embedded::{Font, NAMES};
use flate2::{write::ZlibEncoder, Compression};
use image::{ImageReader, Limits};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Cursor, Write},
};

const WIDTH: f32 = 595.276;
const HEIGHT: f32 = 841.89;
const MARGIN: f32 = 54.0;
const INNER: f32 = WIDTH - 2.0 * MARGIN;
const MAX_BYTES: usize = 128 * 1024 * 1024;

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut writer = ZlibEncoder::new(Vec::new(), Compression::fast());
    writer.write_all(data)?;
    Ok(writer.finish()?)
}

struct Book<'a> {
    pdf: Pdf,
    tree: Ref,
    next: Ref,
    pages: Vec<Ref>,
    fonts: [Font; fonts::COUNT],
    glyphs: HashMap<(bool, char), fonts::Glyph>,
    page_fonts: [bool; fonts::COUNT],
    images: Vec<(String, Ref)>,
    content: Content,
    y: f32,
    cancelled: &'a dyn Fn() -> bool,
    findings: Vec<Value>,
    characters: usize,
    cells: usize,
}

impl<'a> Book<'a> {
    fn new(title: &str, cancelled: &'a dyn Fn() -> bool) -> Self {
        let mut pdf = Pdf::new();
        let mut next = Ref::new(1);
        let tree = next.bump();
        pdf.catalog(next.bump()).pages(tree);
        pdf.document_info(next.bump())
            .title(TextStr(if title.is_empty() {
                "VARIANT-1 artifact"
            } else {
                title
            }))
            .producer(TextStr("VARIANT-1"));
        let fonts = std::array::from_fn(|_| Font::new(next.bump()));
        Self {
            pdf,
            tree,
            next,
            pages: Vec::new(),
            fonts,
            glyphs: HashMap::new(),
            page_fonts: [false; fonts::COUNT],
            images: Vec::new(),
            content: Content::new(),
            y: HEIGHT - MARGIN,
            cancelled,
            findings: Vec::new(),
            characters: 0,
            cells: 0,
        }
    }

    fn check(&self) -> Result<()> {
        ensure!(!(self.cancelled)(), "PDF publication cancelled");
        ensure!(self.pdf.len() <= MAX_BYTES, "PDF exceeds size limit");
        Ok(())
    }

    fn advance(&mut self) -> Result<()> {
        self.check()?;
        ensure!(self.pages.len() < 4096, "too many pages in PDF");
        let id = self.next.bump();
        let stream = self.next.bump();
        let mut page = self.pdf.page(id);
        page.parent(self.tree)
            .contents(stream)
            .media_box(Rect::new(0.0, 0.0, WIDTH, HEIGHT));
        let mut resources = page.resources();
        if !self.page_fonts.contains(&true) {
            self.findings.push(json!({"severity":"warning","code":"pdf_blank_page",
                "message":"PDF page has no extractable text.","location":{"page":self.pages.len()+1}}));
        } else {
            let mut fonts = resources.fonts();
            for (i, used) in self.page_fonts.iter().enumerate() {
                if *used {
                    fonts.pair(NAMES[i], self.fonts[i].reference);
                }
            }
        }
        if !self.images.is_empty() {
            let mut images = resources.x_objects();
            for (name, reference) in self.images.drain(..) {
                images.pair(Name(name.as_bytes()), reference);
            }
        }
        resources.finish();
        page.finish();
        let content = std::mem::replace(&mut self.content, Content::new()).finish();
        self.pdf
            .stream(stream, &deflate(&content)?)
            .filter(Filter::FlateDecode);
        self.pages.push(id);
        self.y = HEIGHT - MARGIN;
        self.page_fonts.fill(false);
        Ok(())
    }

    fn line(&mut self, line: &[(usize, u16)], size: f32) -> Result<()> {
        if self.y - size * 1.45 < MARGIN {
            self.advance()?;
        }
        self.content.begin_text().next_line(MARGIN, self.y);
        let mut encoded = Vec::with_capacity(2 * line.len());
        for run in line.chunk_by(|a, b| a.0 == b.0) {
            let index = run[0].0;
            self.page_fonts[index] = true;
            encoded.clear();
            for (_, cid) in run {
                encoded.extend(cid.to_be_bytes());
            }
            self.content
                .set_font(NAMES[index], size)
                .show(Str(&encoded));
        }
        self.content.end_text();
        self.y -= size * 1.45;
        Ok(())
    }

    fn paragraph(&mut self, value: &str, size: f32, strong: bool) -> Result<()> {
        let mut line = Vec::with_capacity(100);
        for source in value.split('\n') {
            self.check()?;
            let mut width = 0.0;
            if source.is_empty() {
                self.y -= size * 0.8;
                continue;
            }
            for ch in source.replace('\t', "    ").chars() {
                ensure!(
                    (ch as u32) <= 0xffff,
                    "PDF cannot preserve supplementary U+{:05X}",
                    ch as u32
                );
                let glyph = match self.glyphs.get(&(strong, ch)) {
                    Some(glyph) => *glyph,
                    None => {
                        let found = fonts::find(ch, strong)?.with_context(|| {
                            format!("PDF font coverage cannot represent U+{:04X}", ch as u32)
                        })?;
                        self.glyphs.insert((strong, ch), found);
                        found
                    }
                };
                let dx = glyph.width * size;
                if !line.is_empty() && (width + dx > INNER || line.len() >= 4096) {
                    self.line(&line, size)?;
                    line.clear();
                    width = 0.0;
                }
                line.push((glyph.font, self.fonts[glyph.font].cid(ch, glyph)?));
                width += dx;
                self.characters += 1;
                if self.characters.is_multiple_of(4096) {
                    self.check()?;
                }
            }
            if !line.is_empty() {
                self.line(&line, size)?;
                line.clear();
            }
        }
        Ok(())
    }

    fn picture(&mut self, block: &Value) -> Result<()> {
        let (_, data) = image(block)?;
        let mut reader =
            ImageReader::new(Cursor::new(STANDARD.decode(data)?)).with_guessed_format()?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let decoded = reader.decode()?;
        let (w, h) = (decoded.width() as i32, decoded.height() as i32);
        ensure!(
            w > 0 && h > 0 && i64::from(w) * i64::from(h) <= 32 * 1024 * 1024,
            "PDF image dimensions exceed bound"
        );
        let inches = match &block["width_in"] {
            Value::Null => 6.0,
            Value::String(s) => s.trim().parse::<f64>()?,
            v => v.as_f64().context("invalid width_in")?,
        };
        ensure!((0.1..=20.0).contains(&inches), "invalid PDF image width");
        let mut width = (inches as f32 * 72.0).min(INNER);
        let mut height = width * h as f32 / w as f32;
        let max_height = HEIGHT - 2.0 * MARGIN - 24.0;
        if height > max_height {
            width *= max_height / height;
            height = max_height;
        }
        if self.y - height < MARGIN {
            self.advance()?;
        }
        let alpha = if decoded.color().has_alpha() {
            let rgba = decoded.to_rgba8();
            let mask: Vec<u8> = rgba.pixels().map(|v| v.0[3]).collect();
            let id = self.next.bump();
            let data = deflate(&mask)?;
            let mut obj = self.pdf.image_xobject(id, &data);
            obj.filter(Filter::FlateDecode);
            obj.width(w).height(h).bits_per_component(8);
            obj.color_space().device_gray();
            Some(id)
        } else {
            None
        };
        self.check()?;
        let reference = self.next.bump();
        let data = deflate(&decoded.into_rgb8())?;
        let mut picture = self.pdf.image_xobject(reference, &data);
        picture.filter(Filter::FlateDecode);
        picture.width(w).height(h).bits_per_component(8);
        picture.color_space().device_rgb();
        if let Some(id) = alpha {
            picture.s_mask(id);
        }
        picture.finish();
        let name = format!("Im{}", self.images.len());
        self.content
            .save_state()
            .transform([width, 0.0, 0.0, height, MARGIN, self.y - height])
            .x_object(Name(name.as_bytes()))
            .restore_state();
        self.images.push((name, reference));
        self.y -= height + 10.0;
        let alt = text(&block["alt"])?;
        if !alt.is_empty() {
            self.paragraph(&alt, 9.0, false)?;
        }
        Ok(())
    }

    fn block(&mut self, block: &Value) -> Result<()> {
        self.check()?;
        match block["type"].as_str().unwrap_or_default() {
            "heading" => self.paragraph(
                &text(&block["text"])?,
                if block["level"] == 1 { 14.0 } else { 12.0 },
                true,
            )?,
            "bullets" => {
                for v in list(&block["items"])?.iter().take(10_000) {
                    self.paragraph(&format!("- {}", text(v)?), 10.0, false)?;
                }
            }
            "table" => {
                for row in list(&block["rows"])?.iter().take(50_000) {
                    let cells = row.as_array().context("PDF table rows must be arrays")?;
                    self.cells += cells.len();
                    ensure!(self.cells <= 500_000, "PDF table exceeds cell limit");
                    let values = cells.iter().map(text).collect::<Result<Vec<_>>>()?;
                    self.paragraph(&values.join(" | "), 10.0, false)?;
                }
            }
            "image" => self.picture(block)?,
            "page_break" => return self.advance(),
            _ => self.paragraph(&text(&block["text"])?, 10.0, false)?,
        }
        self.y -= 5.0;
        Ok(())
    }

    fn finish(mut self, metrics: &mut Value) -> Result<(Vec<u8>, Vec<Value>)> {
        if self.pages.is_empty() || self.page_fonts.contains(&true) || !self.images.is_empty() {
            self.advance()?;
        }
        self.check()?;
        self.pdf
            .pages(self.tree)
            .kids(self.pages.iter().copied())
            .count(self.pages.len() as i32);
        for (index, font) in self.fonts.into_iter().enumerate() {
            ensure!(!(self.cancelled)(), "PDF publication cancelled");
            font.embed(&mut self.pdf, &mut self.next, index)?;
        }
        let payload = self.pdf.finish();
        ensure!(payload.len() <= MAX_BYTES, "PDF exceeds size limit");
        metrics["pages"] = self.pages.len().into();
        metrics["blank_pages"] = self
            .findings
            .iter()
            .filter(|v| v["code"] == "pdf_blank_page")
            .count()
            .into();
        Ok((payload, self.findings))
    }
}

pub(super) fn build(
    spec: &Value,
    cancelled: &dyn Fn() -> bool,
    metrics: &mut Value,
) -> Result<(Vec<u8>, Vec<Value>)> {
    let title = text(&spec["title"])?;
    let mut book = Book::new(&title, cancelled);
    if !title.trim().is_empty() {
        book.paragraph(title.trim(), 16.0, true)?;
        book.y -= 12.0;
    }
    for block in blocks(spec)? {
        book.block(block)?;
    }
    book.finish(metrics)
}
