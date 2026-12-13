use super::{fonts, text};
use crate::artifacts::ArtifactStore;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Transform};
use ttf_parser::OutlineBuilder;

#[derive(Default)]
struct Outline(PathBuilder);

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

struct Shape {
    path: Option<Path>,
    width: f32,
    scale: f32,
}

impl Shape {
    fn new(ch: char) -> Result<Self> {
        let glyph = match fonts::find(ch, false)? {
            Some(glyph) => glyph,
            None => fonts::find('□', false)?.context("missing substitute glyph")?,
        };
        let font = fonts::face(glyph.font)?;
        let mut pen = Outline::default();
        font.outline_glyph(glyph.id, &mut pen);
        Ok(Self {
            path: pen.0.finish(),
            width: 12.0 * glyph.width,
            scale: 12.0 / f32::from(font.units_per_em()),
        })
    }
}

fn page(
    source: &str,
    cache: &mut HashMap<char, Shape>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let mut image = Pixmap::new(1200, 800).context("failed to allocate preview")?;
    image.fill(Color::WHITE);
    let mut ink = Paint::default();
    ink.set_color_rgba8(23, 32, 42, 255);
    for (index, line) in source.lines().take(45).enumerate() {
        ensure!(!cancelled(), "preview cancelled");
        let mut x = 48.0;
        let y = 52.0 + index as f32 * 16.0;
        for ch in line.chars().take(512) {
            if ch == '\t' {
                x += 24.0;
                continue;
            }
            if cache.len() >= 4096 {
                cache.clear();
            }
            let shape = match cache.entry(ch) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(Shape::new(ch)?),
            };
            if x + shape.width > 1152.0 {
                break;
            }
            if let Some(path) = &shape.path {
                image.fill_path(
                    path,
                    &ink,
                    FillRule::Winding,
                    Transform::from_row(shape.scale, 0.0, 0.0, -shape.scale, x, y),
                    None,
                );
            }
            x += shape.width;
        }
    }
    Ok(image.encode_png()?)
}

fn pages(spec: &Value, family: &str, cancelled: &dyn Fn() -> bool) -> Result<Vec<String>> {
    match family {
        "slides" => text::list(&spec["slides"])?
            .iter()
            .take(100)
            .map(|slide| {
                ensure!(!cancelled(), "preview cancelled");
                let mut result = text::text(&slide["title"])?;
                result.push('\n');
                for block in text::blocks(slide)? {
                    result.push('\n');
                    if block["type"] == "image" {
                        result.push_str(&format!("[Image: {}]", text::text(&block["alt"])?));
                    } else {
                        result.push_str(&text::text(&block["text"])?);
                    }
                    if result.len() >= 48_000 {
                        break;
                    }
                }
                Ok(result)
            })
            .collect(),
        "sheets" => text::list(&spec["sheets"])?
            .iter()
            .take(50)
            .map(|sheet| {
                ensure!(!cancelled(), "preview cancelled");
                let mut lines = vec![sheet["name"].as_str().unwrap_or("Sheet").to_string()];
                for row in text::list(&sheet["rows"])?
                    .iter()
                    .take(35)
                    .filter_map(Value::as_array)
                {
                    lines.push(
                        row.iter()
                            .take(512)
                            .map(text::text)
                            .collect::<Result<Vec<_>>>()?
                            .join(" | "),
                    );
                }
                Ok(lines.join("\n"))
            })
            .collect(),
        _ => {
            let mut blocks = Vec::new();
            for block in text::blocks(spec)? {
                blocks.push(if block["type"] == "image" {
                    json!({"text":format!("[Image: {}]",text::text(&block["alt"])?)})
                } else {
                    block.clone()
                });
            }
            let source = text::build(
                &json!({"title":spec["title"],"blocks":blocks}),
                "md",
                cancelled,
            )?;
            let lines: Vec<&str> = std::str::from_utf8(&source)?.lines().take(4500).collect();
            Ok(lines.chunks(45).map(|lines| lines.join("\n")).collect())
        }
    }
}

#[derive(Default)]
pub(super) struct Previews {
    refs: HashMap<&'static str, Vec<String>>,
    shapes: HashMap<char, Shape>,
}

impl Previews {
    pub fn render(
        &mut self,
        store: &ArtifactStore,
        chat: &str,
        spec: &Value,
        format: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let family = match format {
            "pptx" if spec["slides"].is_array() => "slides",
            "xlsx" if spec["sheets"].is_array() => "sheets",
            _ => "document",
        };
        if let Some(saved) = self.refs.get(family) {
            return Ok(json!(saved));
        }
        let mut refs = vec![];
        for source in pages(spec, family, cancelled)? {
            ensure!(!cancelled(), "preview cancelled");
            let png = page(&source, &mut self.shapes, cancelled)?;
            refs.push(store.put_bytes(&png, "image/png", "artifact_preview", chat)?);
        }
        let result = json!(refs);
        self.refs.insert(family, refs);
        Ok(result)
    }
}
