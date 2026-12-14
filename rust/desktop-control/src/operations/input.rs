use super::{id, text, INVALID, STALE};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

fn point(
    args: &mut Value,
    input: &Value,
    view: &Value,
    x: &str,
    y: &str,
    shot: bool,
) -> Result<()> {
    ensure!(shot, "Point input requires an approved screenshot.");
    for (key, limit) in [(x, "width"), (y, "height")] {
        let value = input[key].as_u64().context(INVALID)?;
        ensure!(value < view[limit].as_u64().context(STALE)?, STALE);
        args[key] = value.into();
    }
    Ok(())
}

fn exact(input: &Value, keys: &[&str]) -> Result<()> {
    let fields = input.as_object().context(INVALID)?;
    ensure!(
        fields.keys().all(|name| keys.contains(&name.as_str())),
        INVALID
    );
    Ok(())
}

fn target(request: &Value, view: &Value) -> Result<String> {
    let details = &request["details"];
    let item = &details["target"];
    let token = id(&request["binding"]["target"])?;
    ensure!(
        details["include_text"] == true
            && id(&item["ref"])?.starts_with(&format!("{}:", id(&details["view_id"])?)),
        INVALID
    );
    let mut matches = view["controls"]
        .as_array()
        .context(STALE)?
        .iter()
        .filter(|row| row["ref"] == token);
    let control = matches.next().context(STALE)?;
    ensure!(
        matches.next().is_none()
            && control["actionable"] == true
            && control["name"] == item["name"]
            && control["role"] == item["role"],
        STALE
    );
    Ok(token.into())
}

fn literal(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
        .context(INVALID)
}

pub(super) fn prepare(request: &Value, view: &Value) -> Result<(&'static str, Value)> {
    let binding = &request["binding"];
    let window = &binding["window"];
    let details = &request["details"];
    let op = text(request, "action");
    let input = &details["input"];
    let shot = details["include_screenshot"] == true;
    ensure!(
        details["view_id"].is_string()
            && ["width", "height", "snapshot_id"]
                .iter()
                .all(|key| binding[key] == view[key])
            && ["include_text", "include_screenshot"]
                .iter()
                .all(|k| details[k] == view[k]),
        STALE
    );
    let mut args =
        json!({"pid":window["pid"],"window_id":window["hwnd"],"delivery_mode":"background"});
    if !matches!(op, "set_value" | "click") {
        ensure!(
            details["target"].is_null() && binding["target"].is_null(),
            INVALID
        );
    }
    let method = match op {
        "click" => {
            let has_target = !details["target"].is_null();
            if has_target {
                exact(input, &["button", "count", "action"])?;
                ensure!(
                    input.get("action").is_none_or(|a| a == "invoke")
                        && input.get("button").is_none_or(|b| b == "left")
                        && input.get("count").is_none_or(|v| v == 1),
                    "Requested control action is unavailable."
                );
                args["element_token"] = target(request, view)?.into();
                "click"
            } else {
                exact(input, &["button", "count", "x", "y"])?;
                ensure!(binding["target"].is_null(), INVALID);
                point(&mut args, input, view, "x", "y", shot)?;
                match (text(input, "button"), input["count"].as_u64()) {
                    ("left", Some(1)) => "click",
                    ("left", Some(2)) => "double_click",
                    ("right", Some(1)) => "right_click",
                    _ => bail!("Unsupported mouse gesture."),
                }
            }
        }
        "set_value" => {
            exact(input, &["value"])?;
            args.as_object_mut().unwrap().remove("delivery_mode");
            args["element_token"] = target(request, view)?.into();
            args["value"] = literal(&input["value"])?.into();
            "set_value"
        }
        "type_text" => {
            exact(input, &["text"])?;
            let value = literal(&input["text"])?;
            ensure!(!value.is_empty(), INVALID);
            args["text"] = value.into();
            "type_text"
        }
        "press_key" => {
            exact(input, &["keys"])?;
            let keys = match &input["keys"] {
                Value::String(s) => s.split('+').collect::<Vec<_>>(),
                Value::Array(list) => list.iter().map(literal).collect::<Result<Vec<_>>>()?,
                _ => bail!(INVALID),
            };
            ensure!(
                (1..=16).contains(&keys.len())
                    && keys.iter().all(|s| !s.is_empty()
                        && s.len() <= 32
                        && s.is_ascii()
                        && !s.chars().any(char::is_control)),
                INVALID
            );
            if keys.len() == 1 {
                args["key"] = keys[0].into();
                "press_key"
            } else {
                args["keys"] = json!(keys);
                "hotkey"
            }
        }
        "scroll" => {
            exact(input, &["delta", "x", "y"])?;
            point(&mut args, input, view, "x", "y", shot)?;
            let delta = input["delta"]
                .as_i64()
                .filter(|n| *n != 0)
                .context(INVALID)?;
            args["direction"] = if delta > 0 { "down" } else { "up" }.into();
            args["amount"] = (delta.unsigned_abs() / 100).clamp(1, 20).into();
            "scroll"
        }
        "drag" => {
            exact(input, &["from_x", "from_y", "to_x", "to_y"])?;
            point(&mut args, input, view, "from_x", "from_y", shot)?;
            point(&mut args, input, view, "to_x", "to_y", shot)?;
            "drag"
        }
        _ => bail!(INVALID),
    };
    Ok((method, args))
}
