use super::{field, nonce, request::visible, Live};
use crate::artifact_tools::ArtifactTools;
use crate::artifacts::ArtifactStore;
use crate::broker::ToolCall;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;

const INVALID: &str = "Cannot verify the desktop response.";

fn public_window(record: &Value) -> Value {
    let mut view = json!({});
    for key in [
        "window_id",
        "app",
        "title",
        "hwnd",
        "pid",
        "bounds",
        "foreground",
        "minimized",
        "live",
    ] {
        view[key] = record[key].clone();
    }
    view
}

fn bounded(value: &Value, limit: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= limit && visible(s))
}

fn usable(record: &Value) -> bool {
    let Some(pid) = record["pid"]
        .as_u64()
        .filter(|n| (2..=u32::MAX as u64).contains(n))
    else {
        return false;
    };
    let Some(hwnd) = record["hwnd"].as_u64().filter(|n| *n > 0 && *n < (1 << 53)) else {
        return false;
    };
    let Some(rect) = record["bounds"].as_array().filter(|v| {
        v.len() == 4
            && v.iter()
                .all(|n| n.as_i64().is_some_and(|x| i32::try_from(x).is_ok()))
    }) else {
        return false;
    };
    let [l, t, r, b] = std::array::from_fn(|i| rect[i].as_i64().unwrap());
    field(record, "window_id") == format!("cua:{pid}:{hwnd}")
        && field(record, "app") == format!("cua-app:{pid}")
        && bounded(&record["executable"], 512)
        && bounded(&record["title"], 1024)
        && record["birth"]
            .as_f64()
            .is_some_and(|s| s.is_finite() && s > 0.)
        && l < r
        && t < b
        && record["live"] == true
        && record["foreground"].is_boolean()
        && record["minimized"] == false
}

pub(super) fn windows(request: &Value, reply: &Value) -> Result<(Live, Value)> {
    ensure!(
        reply.get("data_b64").is_none() && reply.get("view").is_none(),
        INVALID
    );
    let rows = reply["windows"]
        .as_array()
        .filter(|v| v.len() <= 4096)
        .context(INVALID)?;
    let query = field(&request["details"]["input"], "query").to_lowercase();
    let mut seen = HashSet::new();
    let mut windows = Vec::new();
    for row in rows {
        if !usable(row) {
            continue;
        }
        ensure!(seen.insert(field(row, "window_id")), INVALID);
        if windows.len() < 200
            && ["app", "title", "executable"]
                .iter()
                .any(|k| field(row, k).to_lowercase().contains(&query))
        {
            windows.push(row.clone());
        }
    }
    let list = Value::Array(windows.iter().map(public_window).collect());
    Ok((
        Live {
            windows,
            view: Value::Null,
        },
        list,
    ))
}

fn controls(view: &Value, id: &str, text: bool) -> Result<(Value, Value)> {
    let mut public = vec![];
    let mut private = vec![];
    let mut seen = HashSet::new();
    let rows = view["controls"]
        .as_array()
        .filter(|v| v.len() <= 400 && (text || v.is_empty()))
        .context(INVALID)?;
    for (index, item) in rows.iter().enumerate() {
        if !bounded(&item["name"], 1024) || !bounded(&item["role"], 120) {
            continue;
        }
        let actionable = item["actionable"] == true;
        let token = field(item, "ref");
        ensure!(
            !actionable
                || (!token.is_empty()
                    && token.len() <= 1024
                    && !token.chars().any(char::is_control)
                    && seen.insert(token)),
            INVALID
        );
        ensure!(
            item["bounds"].is_null()
                || item["bounds"]
                    .as_array()
                    .is_some_and(|v| v.len() == 4 && v.iter().all(Value::is_i64)),
            INVALID
        );
        let mut record = json!({"id":index,"ref":format!("{id}:{index}"),"name":item["name"],"role":item["role"],
            "bounds":item["bounds"],"actionable":actionable,"offscreen":false,"text":null,"state":null,"value":null});
        public.push(record.clone());
        record["token"] = json!(token);
        private.push(record);
    }
    Ok((Value::Array(public), Value::Array(private)))
}

pub(super) fn image_bytes(request: &Value, reply: &Value) -> Result<Option<Vec<u8>>> {
    ensure!(
        reply["operation_id"] == request["operation_id"] && reply["ok"] == true,
        INVALID
    );
    if request["details"]["include_screenshot"] != true {
        ensure!(reply.get("data_b64").is_none(), INVALID);
        return Ok(None);
    }
    let width = reply["view"]["width"].as_u64().context(INVALID)?;
    let height = reply["view"]["height"].as_u64().context(INVALID)?;
    ensure!(
        (1..=65536).contains(&width)
            && (1..=65536).contains(&height)
            && width * height <= 16_777_216,
        INVALID
    );
    let b64 = reply["data_b64"]
        .as_str()
        .filter(|s| s.len() <= 8_000_000)
        .context(INVALID)?;
    let bytes = STANDARD.decode(b64).ok().context(INVALID)?;
    ensure!(
        bytes.ends_with(b"\x00\x00\x00\x00IEND\xaeB\x60\x82"),
        INVALID
    );
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width as u32);
    limits.max_image_height = Some(height as u32);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok().context(INVALID)?;
    ensure!(
        width == u64::from(image.width()) && height == u64::from(image.height()),
        INVALID
    );
    Ok(Some(bytes))
}

fn checked_window<'a>(request: &Value, reply: &'a Value) -> Result<&'a Value> {
    let window = &reply["window"];
    let expected = &request["binding"]["window"];
    ensure!(
        usable(window)
            && (request["action"] != "focus"
                || (expected["foreground"] == true && window["foreground"] == true))
            && ["window_id", "app", "pid", "hwnd", "birth", "executable"]
                .iter()
                .all(|key| expected[key] == window[key]),
        INVALID
    );
    Ok(window)
}

pub(super) fn view(
    store: Arc<ArtifactStore>,
    call: &ToolCall,
    request: &Value,
    reply: &Value,
    mut live: Live,
) -> Result<(Live, Value)> {
    let window = checked_window(request, reply)?;
    let view = &reply["view"];
    let image = image_bytes(request, reply)?;
    let text = request["details"]["include_text"] == true;
    let id = nonce()?;
    let (public, items) = controls(view, &id, text)?;
    let count = public.as_array().unwrap().len();
    let w = view["width"].as_u64().context(INVALID)?;
    let h = view["height"].as_u64().context(INVALID)?;
    ensure!(
        w > 0 && h > 0 && w <= 65536 && h <= 65536 && bounded(&view["snapshot_id"], 512),
        INVALID
    );
    let mut projected = json!({"schema":"variant1.desktop-view-result.v2","id":id,"observation_id":id,
        "window_id":window["window_id"],"window":public_window(window),"title":window["title"],
        "hwnd":window["hwnd"],"pid":window["pid"],"mode":"uia","text_included":text,
        "screenshot_included":image.is_some(),"screenshot":null,
        "coordinate_space":if image.is_some(){"screenshot"}else{"window"},"controls":public,
        "control_page":{"returned":count,"total":count,"has_more":false}});
    if !matches!(field(request, "action"), "observe" | "focus") {
        ensure!(reply["input_sent"] == true, INVALID);
        projected["input_sent"] = true.into();
        projected["action_status"] = "sent".into();
        projected["observation_status"] = "ok".into();
        projected["action"] = json!({"operation_id":request["operation_id"],"action":request["action"],"input_sent":true});
    }
    live.windows
        .retain(|w| w["window_id"] != window["window_id"]);
    live.windows.push(window.clone());
    live.view = json!({"id":id,"window":window,"controls":items,"width":w,"height":h,"snapshot_id":view["snapshot_id"],
        "include_screenshot":image.is_some(),"include_text":text});
    if let Some(bytes) = image {
        let reference =
            store.put_bytes(&bytes, "image/png", "desktop_screenshot", &call.chat_id)?;
        let handle = ArtifactTools::new(
            store,
            &call.cwd,
            &call.chat_id,
            &call.origin,
            &call.dispatch,
        )?
        .blob(&reference)?;
        projected["image"] = handle;
        projected["screenshot"] = json!({"width":w,"height":h,"image_ref":reference,"media_type":"image/png",
            "origin_x":window["bounds"][0],"origin_y":window["bounds"][1]});
    }
    Ok((live, projected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_requires_a_correlated_foreground_view_even_on_success() {
        let target = json!({"window_id":"cua:41:7","app":"cua-app:41","title":"Editor",
            "hwnd":7,"pid":41,"bounds":[0,0,300,200],"foreground":true,
            "minimized":false,"live":true,"birth":123456.75,"executable":"fixture-editor"});
        let mut request = json!({"action":"focus","binding":{"window":target}});
        let mut reply = json!({"ok":true,"window":target});
        assert!(checked_window(&request, &reply).is_ok());
        for (key, value) in [
            ("birth", json!(123457.5)),
            ("pid", json!(42)),
            ("hwnd", json!(8)),
            ("foreground", Value::Null),
            ("foreground", json!(false)),
        ] {
            reply["window"] = target.clone();
            reply["window"][key] = value;
            assert!(checked_window(&request, &reply).is_err(), "{key}");
        }
        request["binding"]["window"]["foreground"] = false.into();
        assert!(checked_window(&request, &reply).is_err());
        request["action"] = "observe".into();
        assert!(checked_window(&request, &reply).is_ok());
        request["action"] = "type_text".into();
        assert!(checked_window(&request, &reply).is_ok());
    }
}
