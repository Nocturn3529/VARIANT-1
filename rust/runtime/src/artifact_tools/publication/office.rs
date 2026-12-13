use super::text::{blocks, list as array, text};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{GenericImageView, ImageFormat, ImageReader, Limits};
use serde_json::Value;
use std::io::Cursor;

mod docx;
mod package;
mod pptx;
mod template;
mod validation;
mod xlsx;

#[cfg(test)]
mod tests;

use package::{Package, Relations};

const MAX_CELLS: usize = 500_000;
const MAX_ROWS: usize = 50_000;
const MAX_PACKAGE: usize = 128 * 1024 * 1024;
const MAX_PARTS: usize = 4096;
const EMU: f64 = 914_400.0;
const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const MIME: &str = "application/vnd.openxmlformats-officedocument.";

pub(super) fn build(spec: &Value, format: &str, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    check(cancelled)?;
    ensure!(
        spec.is_object(),
        "expected an Office artifact specification"
    );
    ensure!(
        serde_json::to_vec(spec)?.len() <= 16 * 1024 * 1024,
        "artifact specification exceeds 16 MiB"
    );
    let top = blocks(spec)?;
    if !spec["slides"].is_null() {
        ensure!(
            format == "pptx",
            "slides are supported only by the PPTX builder"
        );
        ensure!(
            top.is_empty(),
            "PPTX spec cannot mix top-level blocks with slides"
        );
    }
    let mut package = Package::new(cancelled);
    let part = match format {
        "docx" => docx::render(&mut package, spec, top)?,
        "pptx" => pptx::render(&mut package, spec)?,
        "xlsx" => {
            ensure!(
                !top.iter().any(|block| kind(block) == "image"),
                "xlsx cannot render image blocks"
            );
            xlsx::render(&mut package, spec)?
        }
        _ => bail!("unsupported Office artifact format"),
    };
    package.finish(part, &text(&spec["title"])?)
}

pub(super) fn analyze(payload: &[u8], format: &str, metrics: &mut Value) -> Result<Vec<Value>> {
    validation::validate(payload, format, metrics)
}

#[cfg(test)]
fn validate(payload: &[u8], format: &str) -> Result<Vec<Value>> {
    analyze(payload, format, &mut serde_json::json!({}))
}

pub(super) fn normalized_sha256(payload: &[u8]) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for (name, bytes) in validation::unpack(payload)? {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(bytes);
        digest.update([0]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn check(cancelled: &dyn Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(crate::artifact_tools::Cancelled.into());
    }
    Ok(())
}

fn kind(block: &Value) -> &str {
    block["type"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("paragraph")
}

fn escape(value: &str) -> Result<String> {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            '\u{0}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {
                bail!("illegal XML character in artifact text")
            }
            _ => out.push(c),
        }
    }
    Ok(out)
}

fn rows<'a>(block: &'a Value, remaining: &mut usize) -> Result<(Vec<&'a [Value]>, usize)> {
    let rows: Vec<_> = array(&block["rows"])?
        .iter()
        .take(MAX_ROWS)
        .filter_map(|v| v.as_array().map(Vec::as_slice))
        .collect();
    let width = rows.iter().map(|r| r.len()).max().unwrap_or_default();
    let count = rows
        .len()
        .checked_mul(width)
        .context("table cell count exceeds bound")?;
    *remaining = remaining
        .checked_sub(count)
        .context("table cell count exceeds bound")?;
    Ok((rows, width))
}

fn number(value: &Value, default: f64) -> Result<f64> {
    if value.is_null() {
        return Ok(default);
    }
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
        .context("expected finite image geometry")
}

struct Picture {
    bytes: Vec<u8>,
    extension: &'static str,
    width: f64,
    height: f64,
    alt: String,
}

impl Picture {
    fn read(block: &Value, default_width: f64) -> Result<Self> {
        ensure!(
            block["path"].is_null() || block["path"] == "",
            "image.path is not reproducible, embed image.data_base64"
        );
        let encoded = block["data_base64"]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("image block requires non-empty data_base64 PNG/JPEG bytes")?;
        let bytes = STANDARD
            .decode(encoded)
            .context("image.data_base64 is not valid base64")?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= 12 * 1024 * 1024,
            "image bytes are empty or exceed the 12 MiB image bound"
        );
        let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
        let (extension, mime) = match reader.format() {
            Some(ImageFormat::Png) => ("png", "image/png"),
            Some(ImageFormat::Jpeg) => ("jpeg", "image/jpeg"),
            _ => bail!("expected PNG or JPEG image bytes"),
        };
        ensure!(
            block["mime_type"]
                .as_str()
                .is_none_or(|s| s.eq_ignore_ascii_case(mime)),
            "image mime_type disagrees with its bytes"
        );
        let mut limits = Limits::default();
        limits.max_image_width = Some(16_384);
        limits.max_image_height = Some(16_384);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let (pixels_w, pixels_h) = reader
            .decode()
            .context("image bytes cannot be opened")?
            .dimensions();
        ensure!(pixels_w > 0 && pixels_h > 0, "unexpected image dimensions");
        let width = number(&block["width_in"], default_width)?;
        ensure!(
            (0.1..=20.0).contains(&width),
            "image.width_in must be between 0.1 and 20 inches"
        );
        let height = width * f64::from(pixels_h) / f64::from(pixels_w);
        Ok(Self {
            bytes,
            extension,
            width,
            height,
            alt: escape(&text(&block["alt"])?.chars().take(255).collect::<String>())?,
        })
    }
}
