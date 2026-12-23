use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
    imageops::FilterType,
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, Rgb, RgbImage,
};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    io::{Cursor, Write},
    sync::Mutex,
};

pub(super) const MAX_PATH_BYTES: u64 = 40 * 1024 * 1024;
const MAX_INLINE_B64: usize = 8_000_000;
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 48_000_000;
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;
const OUTPUT_BYTES: usize = 3_800_000;
static DECODER: Mutex<()> = Mutex::new(());

pub(super) struct Observation {
    pub block: Value,
    pub b64_len: usize,
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > OUTPUT_BYTES - self.0.len() {
            return Err(std::io::Error::other("image exceeds output budget"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Output {
    fn observation(self, mime: &str) -> Observation {
        let mut url = format!("data:{mime};base64,");
        let start = url.len();
        STANDARD.encode_string(self.0, &mut url);
        let b64_len = url.len() - start;
        let mut block = json!({"type":"image_url","image_url":{"detail":"high"}});
        block["image_url"]["url"] = url.into();
        Observation { block, b64_len }
    }
}

pub(super) fn snapshot(raw: &str, mime: &str, tiles: bool) -> Result<Vec<Observation>> {
    ensure!(
        !raw.is_empty() && raw.len() <= MAX_INLINE_B64,
        "invalid image size"
    );
    let bytes = STANDARD.decode(raw).context("invalid image encoding")?;
    let format = image::guess_format(&bytes)?;
    ensure!(
        matches!(format, ImageFormat::Png | ImageFormat::Jpeg) && mime == format.to_mime_type(),
        "invalid image type"
    );
    prepare(&bytes, mime, tiles)
}

pub(super) fn inline(raw: &str) -> Result<Vec<u8>> {
    let mut data = raw.trim();
    if data
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
    {
        data = data.split_once(',').context("invalid image data URL")?.1;
    }
    let mut encoded: String = data
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(MAX_INLINE_B64 + 1)
        .collect();
    ensure!(
        !encoded.is_empty() && encoded.len() <= MAX_INLINE_B64,
        "invalid image data"
    );
    while !encoded.len().is_multiple_of(4) {
        encoded.push('=');
    }
    STANDARD.decode(encoded).context("invalid image data")
}

fn fit(frame: &DynamicImage, edge: u32) -> Cow<'_, DynamicImage> {
    let longest = frame.width().max(frame.height());
    if longest <= edge {
        return Cow::Borrowed(frame);
    }
    let scale = edge as f64 / longest as f64;
    let dimension = |n: u32| ((n as f64 * scale).round_ties_even() as u32).max(1);
    Cow::Owned(frame.resize_exact(
        dimension(frame.width()),
        dimension(frame.height()),
        FilterType::Lanczos3,
    ))
}

fn opaque(frame: &DynamicImage) -> RgbImage {
    if !frame.color().has_alpha() {
        return frame.to_rgb8();
    }
    let pixels = frame.to_rgba8();
    RgbImage::from_fn(frame.width(), frame.height(), |x, y| {
        let [r, g, b, a] = pixels.get_pixel(x, y).0;
        let blend =
            |v: u8| ((u32::from(v) * u32::from(a) + 255 * u32::from(255 - a) + 127) / 255) as u8;
        Rgb([blend(r), blend(g), blend(b)])
    })
}

fn encode(frame: &DynamicImage, lossless: bool, edge: u32) -> Result<Observation> {
    if lossless {
        let mut previous = u32::MAX;
        for size in [edge, 1800, 1600, 1280] {
            let size = size.min(edge).min(frame.width().max(frame.height()));
            if size >= previous {
                continue;
            }
            previous = size;
            let image = fit(frame, size);
            let mut output = Output(Vec::new());
            if PngEncoder::new(&mut output)
                .write_image(
                    image.as_bytes(),
                    image.width(),
                    image.height(),
                    image.color().into(),
                )
                .is_ok()
            {
                return Ok(output.observation("image/png"));
            }
        }
    }
    let rgb = opaque(&fit(frame, if lossless { edge.min(1600) } else { edge }));
    for quality in [92, 86, 78] {
        let mut output = Output(Vec::new());
        if JpegEncoder::new_with_quality(&mut output, quality)
            .encode_image(&rgb)
            .is_ok()
        {
            return Ok(output.observation("image/jpeg"));
        }
    }
    bail!("image cannot fit the output budget")
}

pub(super) fn prepare(bytes: &[u8], mime: &str, tiles: bool) -> Result<Vec<Observation>> {
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_PATH_BYTES,
        "invalid image size"
    );
    let _guard = DECODER
        .lock()
        .map_err(|_| anyhow::anyhow!("image decoder unavailable"))?;
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let lossless = matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Bmp))
        || matches!(mime, "image/png" | "image/bmp" | "image/x-png");
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    ensure!(
        width > 0
            && height > 0
            && width <= MAX_DIMENSION
            && height <= MAX_DIMENSION
            && u64::from(width) * u64::from(height) <= MAX_PIXELS
            && decoder.total_bytes() <= MAX_DECODED_BYTES,
        "image exceeds pixel budget"
    );
    let orientation = decoder.orientation()?;
    let mut frame = DynamicImage::from_decoder(decoder)?;
    frame.apply_orientation(orientation);
    let (w, h) = (frame.width(), frame.height());
    let mut images = vec![encode(&frame, lossless, 2048)?];
    if tiles && lossless && w >= 1200 && h >= 700 && w * h >= 900_000 {
        let overlap = |d: u32| ((f64::from(d) * 0.025).round_ties_even() as u32).max(8);
        let (x, y) = (overlap(w), overlap(h));
        for (top, bottom) in [(0, h / 2 + y), (h / 2 - y, h)] {
            for (left, right) in [(0, w / 2 + x), (w / 2 - x, w)] {
                let tile = frame.crop_imm(left, top, right - left, bottom - top);
                images.push(encode(&tile, true, 1400)?);
            }
        }
    }
    Ok(images)
}
