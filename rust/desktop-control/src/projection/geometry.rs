use anyhow::{ensure, Context, Result};
use serde_json::Value;

type Rect = [i64; 4];
const MAX_POSITION: i64 = 1 << 20;
const MAX_DIMENSION: i64 = 65_536;
const UNPROVEN: &str = "The driver did not supply a verified window screenshot.";

pub(super) fn rect(v: &Value, control: bool) -> Option<Rect> {
    let coord = |n: &Value| {
        let f = n.as_f64()?;
        (f.abs() <= MAX_POSITION as f64 && (control || f.fract() == 0.0)).then_some(f as i64)
    };
    let size = |a: &str, b: &str| {
        let n = coord(v.get(a).or_else(|| v.get(b))?)?;
        (v.get(b).is_none_or(|m| coord(m) == Some(n))).then_some(n)
    };
    let [l, t, r, b] = if let Some(values) = v.as_array() {
        let [l, t, r, b] = values.as_slice() else {
            return None;
        };
        [coord(l)?, coord(t)?, coord(r)?, coord(b)?]
    } else {
        let x = coord(&v["x"])?;
        let y = coord(&v["y"])?;
        [x, y, x + size("width", "w")?, y + size("height", "h")?]
    };
    ((1..=MAX_DIMENSION).contains(&(r - l))
        && (1..=MAX_DIMENSION).contains(&(b - t))
        && r <= MAX_POSITION
        && b <= MAX_POSITION)
        .then_some([l, t, r, b])
}

pub(super) fn catalog_bounds(row: &Value) -> Option<Rect> {
    if row["bounds"].is_null() {
        return rect(row, false);
    }
    let bounds = rect(&row["bounds"], false)?;
    if (row.get("x").is_some() || row.get("y").is_some()) && rect(row, false) != Some(bounds) {
        return None;
    }
    Some(bounds)
}

pub(super) struct Frame {
    bounds: Rect,
    pub width: i64,
    pub height: i64,
    image: bool,
}

impl Frame {
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            width: bounds[2] - bounds[0],
            height: bounds[3] - bounds[1],
            image: false,
        }
    }

    pub fn control(&self, row: &Value) -> Option<Value> {
        let [x, y, right, bottom] = self.bounds;
        let sx = self.width as f64 / (right - x) as f64;
        let sy = self.height as f64 / (bottom - y) as f64;
        let scale = |n: i64, s: f64| (n as f64 * s).round_ties_even() as i64;
        let mut local = None;
        for raw in [&row["frame"], &row["bounds"]]
            .into_iter()
            .filter(|v| !v.is_null())
        {
            let [l, t, r, b] = rect(raw, true)?;
            let projected = [
                scale(l - x, sx),
                scale(t - y, sy),
                scale(r - x, sx),
                scale(b - y, sy),
            ];
            if local.is_some_and(|v| v != projected) {
                return None;
            }
            local = Some(projected);
        }
        if self.image && !row["screenshot_frame"].is_null() {
            let pixels = rect(&row["screenshot_frame"], true)?;
            let tolerance = (2.0 * sx.max(sy)).ceil() as i64;
            if local.is_some_and(|points| {
                points
                    .iter()
                    .zip(pixels)
                    .any(|(p, v)| (p - v).abs() > tolerance)
            }) {
                return None;
            }
            local = Some(pixels);
        }
        let Some([l, t, r, b]) = local else {
            return Some(Value::Null);
        };
        (l >= 0 && t >= 0 && r <= self.width && b <= self.height && l < r && t < b)
            .then(|| Value::from([l, t, r, b]))
    }
}

fn image(state: &Value) -> Option<&str> {
    let mut data = None;
    for k in ["_image_base64", "screenshot_base64", "image_base64"] {
        if state[k].is_null() || state[k] == "" {
            continue;
        }
        let s = state[k].as_str()?;
        if s.len() > 8_000_000 || data.is_some_and(|d| d != s) {
            return None;
        }
        data = Some(s);
    }
    let s = data?;
    let bare = s.trim_end_matches('=');
    (!bare.is_empty()
        && s.len().is_multiple_of(4)
        && s.len() - bare.len() <= 2
        && bare
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/')))
    .then_some(s)
}

pub(super) fn capture<'a>(state: &'a Value, frame: &mut Frame) -> Result<&'a str> {
    let error = &state["screenshot_error"];
    ensure!(
        state["screenshot_frame_valid"] == true
            && (error.is_null() || error.as_object().is_some_and(|o| o.is_empty()))
            && state.get("coordinate_frame").is_none_or(|v| v == "window")
            && ["_image_mime_type", "screenshot_mime_type"]
                .iter()
                .all(|k| state.get(k).is_none_or(|v| v == "image/png"))
            && !state["degraded_reason"]
                .as_str()
                .is_some_and(|s| s.starts_with("surface_identity_unproven")),
        UNPROVEN
    );
    let dimension = |key: &str, fallback: &str| {
        state
            .get(key)
            .unwrap_or(&state[fallback])
            .as_i64()
            .filter(|n| (1..=MAX_DIMENSION).contains(n))
            .context(UNPROVEN)
    };
    let width = dimension("screenshot_width", "width")?;
    let height = dimension("screenshot_height", "height")?;
    ensure!(width * height <= 16_777_216, UNPROVEN);
    let scale = match state.get("screenshot_scale") {
        Some(n) => n.as_f64().context(UNPROVEN)?,
        None if frame.width >= frame.height => width as f64 / frame.width as f64,
        None => height as f64 / frame.height as f64,
    };
    ensure!(
        scale > 0.0
            && scale.is_finite()
            && (frame.width as f64 * scale - width as f64).abs() <= 1.0
            && (frame.height as f64 * scale - height as f64).abs() <= 1.0,
        UNPROVEN
    );
    let data = image(state).context(UNPROVEN)?;
    frame.width = width;
    frame.height = height;
    frame.image = true;
    Ok(data)
}
