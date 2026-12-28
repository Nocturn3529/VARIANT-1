mod controls;
mod geometry;

#[cfg(test)]
mod tests;

use anyhow::{ensure, Context, Result};
use geometry::{capture, catalog_bounds, rect, Frame};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const MAX_ID: u64 = (1 << 53) - 1;
const INVALID: &str = "The desktop driver returned an invalid window catalog.";
const STALE: &str = "The window identity or geometry could not be verified. Observe again.";

fn text(value: &Value, max: usize) -> Option<&str> {
    let s = value.as_str()?;
    (s.len() <= max
        && !s.trim().is_empty()
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{ad}'|'\u{34f}'|'\u{61c}'|'\u{180e}'|
                '\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|
                '\u{feff}'|'\u{fffc}'|'\u{fffd}')
        }))
    .then_some(s)
}

fn valid_birth(t: f64) -> bool {
    t > 0.0 && t <= 253_402_300_799.0
}

fn same_birth(row: &Value, birth: f64) -> bool {
    ["pid_started_at", "birth"]
        .iter()
        .all(|k| row.get(k).is_none_or(|v| v.as_f64() == Some(birth)))
}

fn identity(row: &Value, native: &str) -> Option<(u32, u64)> {
    let pid = u32::try_from(row["pid"].as_u64()?).ok()?;
    let hwnd = row[native].as_u64()?;
    if !(2..=i32::MAX as u32).contains(&pid)
        || !(1..=MAX_ID).contains(&hwnd)
        || row.get("process_id").is_some_and(|id| id != pid)
        || row.get("hwnd").is_some_and(|id| id != hwnd)
    {
        return None;
    }
    Some((pid, hwnd))
}

fn succeeded(row: &Value) -> bool {
    row.get("ok").is_none_or(|v| v == true)
        && row.get("isError").is_none_or(|v| v == false)
        && row["error"].is_null()
}

fn visible(row: &Value) -> bool {
    ["visible", "is_visible", "is_on_screen", "live"]
        .iter()
        .all(|k| row.get(k).is_none_or(|v| v == true))
        && ["minimized", "hidden", "is_hidden", "is_minimized"]
            .iter()
            .all(|k| row.get(k).is_none_or(|v| v == false))
}

fn window(
    row: &Value,
    birth: &dyn Fn(u32) -> std::io::Result<f64>,
    births: &mut HashMap<u32, Option<f64>>,
) -> Option<Value> {
    let (pid, hwnd) = identity(row, "window_id")?;
    if !visible(row)
        || !succeeded(row)
        || controls::protected(row)
        || row.get("id").is_some_and(|v| v != hwnd)
        || ["focused", "foreground"]
            .iter()
            .any(|k| row.get(k).is_some_and(|v| !v.is_boolean()))
    {
        return None;
    }
    let title = text(&row["title"], 1024).filter(|s| controls::public_text(s))?;
    let executable = ["app_name", "executable", "app"]
        .iter()
        .find_map(|k| text(&row[k], 512))?
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.trim().is_empty() && controls::public_text(name))?;
    let bounds = catalog_bounds(row)?;
    let started = (*births
        .entry(pid)
        .or_insert_with(|| birth(pid).ok().filter(|t| valid_birth(*t))))?;
    if !same_birth(row, started) {
        return None;
    }
    Some(json!({
        "window_id":format!("cua:{pid}:{hwnd}"), "pid":pid, "hwnd":hwnd,
        "app":format!("cua-app:{pid}"), "executable":executable, "title":title,
        "bounds":bounds,"foreground":row["focused"]==true || row["foreground"]==true,
        "minimized":false, "live":true, "birth":started
    }))
}

fn catalog(payload: &Value) -> Result<&[Value]> {
    ensure!(succeeded(payload), INVALID);
    let rows = if payload.is_array() {
        payload
    } else if payload["windows"].is_null() {
        &payload["items"]
    } else {
        ensure!(payload["items"].is_null(), INVALID);
        &payload["windows"]
    };
    let rows = rows.as_array().context(INVALID)?;
    ensure!(rows.len() <= 4096, INVALID);
    Ok(rows)
}

// Count even an unprojectable competing window. Filtering a protected or
// malformed row must not turn ambiguous focus into a positive observation.
pub(super) fn unique_foreground(payload: &Value, window: &Value) -> Result<bool> {
    let mut marked = catalog(payload)?
        .iter()
        .filter(|row| row["focused"] == true || row["foreground"] == true);
    let Some(row) = marked.next() else {
        return Ok(false);
    };
    Ok(marked.next().is_none()
        && row["pid"] == window["pid"]
        && row["window_id"] == window["hwnd"]
        && row.get("focused").is_none_or(|v| v == true)
        && row.get("foreground").is_none_or(|v| v == true))
}

pub(super) fn windows(
    payload: &Value,
    birth: &dyn Fn(u32) -> std::io::Result<f64>,
) -> Result<Vec<Value>> {
    let rows = catalog(payload)?;
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    for hwnd in rows.iter().filter_map(|r| r["window_id"].as_u64()) {
        if !seen.insert(hwnd) {
            ambiguous.insert(hwnd);
        }
    }
    let mut births = HashMap::new();
    Ok(rows
        .iter()
        .filter(|row| {
            row["window_id"]
                .as_u64()
                .is_some_and(|h| !ambiguous.contains(&h))
        })
        .filter_map(|row| window(row, birth, &mut births))
        .collect())
}

pub(super) fn view(
    window: &Value,
    state: &Value,
    include_text: bool,
    include_screenshot: bool,
) -> Result<Value> {
    let (pid, hwnd) = identity(window, "hwnd").context(STALE)?;
    let bounds = rect(&window["bounds"], false).context(STALE)?;
    let started = window["birth"]
        .as_f64()
        .filter(|t| valid_birth(*t))
        .context(STALE)?;
    ensure!(
        window["live"] == true
            && window["minimized"] == false
            && visible(window)
            && window["window_id"] == format!("cua:{pid}:{hwnd}")
            && window["app"] == format!("cua-app:{pid}")
            && text(&window["title"], 1024).is_some()
            && text(&window["executable"], 512).is_some()
            && succeeded(state)
            && visible(state)
            && !controls::protected(state)
            && same_birth(state, started)
            && identity(state, "window_id") == Some((pid, hwnd))
            && state
                .get("window_title")
                .is_none_or(|title| title == &window["title"])
            && rect(&state["window_bounds"], false) == Some(bounds)
            && state
                .get("bounds")
                .is_none_or(|v| rect(v, false) == Some(bounds)),
        STALE
    );
    let snapshot = controls::token(&state["snapshot_id"])
        .filter(|s| s.len() <= 512)
        .context(STALE)?;
    let mut frame = Frame::new(bounds);
    let data = if include_screenshot {
        Some(capture(state, &mut frame)?)
    } else {
        None
    };
    let controls = if include_text {
        controls::project(state, &frame, &snapshot)?
    } else {
        Vec::new()
    };
    let mut result = json!({"snapshot_id":snapshot,"controls":controls,
        "width":frame.width,"height":frame.height});
    if let Some(data) = data {
        result["data_b64"] = data.into();
    }
    Ok(result)
}
