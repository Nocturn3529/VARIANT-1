use super::{field, nonce, Live};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

const INVALID: &str = "Desktop review requires complete, visible, non-sensitive input.";
const VIEW: &str = "Observe the current desktop window again.";

pub(super) fn visible(text: &str) -> bool {
    static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)(?:-----BEGIN|\b(?:basic|bearer)\s+\S+|\b(?:authorization|bearer|password|passwd|one.time.code|passcode|access[_ -]?token|api[_ -]?key|client[_ -]?secret)\s*[:=]|(?:^|\s)(?:sk-|ghp_|glpat-|github_pat_|xox[bpars]-)|://[^/\s]*@)"
    ).unwrap()
    });
    text.len()<=4096 && !text.chars().any(|c|c.is_control() ||
        matches!(c,'\u{ad}'|'\u{34f}'|'\u{61c}'|'\u{180e}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|
        '\u{2060}'..='\u{206f}'|'\u{feff}'|'\u{fffc}'|'\u{fffd}'|'\u{e0000}'..='\u{e007f}')) &&
        crate::display::redact(text)==text && !SECRETS.is_match(text)
}

fn window_id(row: &Value) -> &Value {
    row.get("window_id")
        .or_else(|| row.get("id"))
        .or_else(|| row.get("hwnd"))
        .unwrap_or(row)
}

fn same_window(window: &Value, id: &Value) -> bool {
    &window["window_id"] == id
        || &window["hwnd"] == id
        || id
            .as_str()
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| window["hwnd"] == n)
}

fn exact(value: &Value, row: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .all(|key| value.get(*key).is_none_or(|v| v == &row[*key]))
}

fn choose<'a>(live: &'a Live, args: &Value) -> Result<&'a Value> {
    let supplied = &args["window"];
    let nested = supplied.get("window").unwrap_or(supplied);
    let mut matches = live.windows.iter().filter(|w| {
        if let Some(name) = args.get("name").and_then(Value::as_str) {
            let name = name.to_lowercase();
            return ["title", "app", "executable"]
                .iter()
                .any(|k| field(w, k).to_lowercase().contains(&name));
        }
        if supplied.is_null() {
            return w["foreground"] == true;
        }
        same_window(w, window_id(nested))
            && exact(nested, w, &["title", "pid", "hwnd", "app", "bounds"])
    });
    let item = matches
        .next()
        .context("Use computer.list_windows to identify the current window first.")?;
    ensure!(
        matches.next().is_none(),
        "Ambiguous desktop window. Select a single window."
    );
    Ok(item)
}

fn control_match(candidate: &Value, target: &Value) -> bool {
    if let Some(id) = target.as_u64() {
        return candidate["id"] == id;
    }
    if let Some(name) = target.as_str() {
        if name.bytes().all(|b| b.is_ascii_digit()) {
            return name.parse::<u64>().is_ok_and(|n| candidate["id"] == n);
        }
        return candidate["name"] == name || candidate["ref"] == name;
    }
    if !exact(
        target,
        candidate,
        &["ref", "name", "role", "bounds", "actionable"],
    ) {
        return false;
    }
    if target
        .get("element_ref")
        .is_some_and(|r| r != &candidate["ref"])
        || ["id", "backend_key"].iter().any(|key| {
            target.get(*key).is_some_and(|r| {
                r.as_u64().or_else(|| r.as_str()?.parse().ok()) != candidate["id"].as_u64()
            })
        })
    {
        return false;
    }
    ["id", "ref", "element_ref", "backend_key", "name"]
        .iter()
        .any(|k| target.get(*k).is_some_and(|v| !v.is_null() && v != ""))
}

fn control(view: &Value, args: &Value) -> Result<(Value, Value)> {
    let Some(target) = args.get("target") else {
        return Ok((Value::Null, Value::Null));
    };
    let mut found = view["controls"]
        .as_array()
        .context(VIEW)?
        .iter()
        .filter(|item| control_match(item, target));
    let item = found
        .next()
        .context("Unknown control. Observe with include_text=True.")?;
    ensure!(
        found.next().is_none() && item["actionable"] == true,
        "Ambiguous or inactive desktop control."
    );
    let details = json!({"ref":item["ref"],"name":item["name"],"role":item["role"]});
    Ok((details, item["token"].clone()))
}

fn points(args: &Value, view: &Value) -> Result<()> {
    for (key, limit) in [
        ("x", "width"),
        ("y", "height"),
        ("from_x", "width"),
        ("from_y", "height"),
        ("to_x", "width"),
        ("to_y", "height"),
    ] {
        if let Some(n) = args.get(key).and_then(Value::as_u64) {
            ensure!(
                n < view[limit].as_u64().context(VIEW)?,
                "Point is outside the approved window."
            );
        }
    }
    Ok(())
}

fn input(args: &Value) -> Result<Value> {
    let mut fields = json!({});
    for key in [
        "query", "button", "count", "action", "x", "y", "text", "keys", "value", "delta", "from_x",
        "from_y", "to_x", "to_y",
    ] {
        if let Some(v) = args.get(key) {
            if let Some(s) = v.as_str() {
                ensure!(visible(s), INVALID)
            }
            if let Some(keys) = v.as_array() {
                ensure!(
                    keys.iter().all(|n| n.as_str().is_some_and(visible)),
                    INVALID
                )
            }
            fields[key] = v.clone();
        }
    }
    if args["operation"] == "click" && args.get("target").is_none() {
        if fields.get("button").is_none() {
            fields["button"] = "left".into()
        }
        if fields.get("count").is_none() {
            fields["count"] = 1.into()
        }
    }
    Ok(fields)
}

pub(super) fn prepare(live: &Live, args: &Value) -> Result<Value> {
    super::descriptor::validate(args)?;
    let op = field(args, "operation");
    let mut details = json!({"window":null,"target":null,"view_id":null,"input":input(args)?,
        "include_text":false,"include_screenshot":false});
    let mut binding = json!({});
    if op != "list_windows" {
        let win = if matches!(op, "focus" | "observe") {
            details["include_screenshot"] =
                json!(op == "observe" && args["include_screenshot"] != false);
            details["include_text"] = json!(op == "focus" || args["include_text"] == true);
            choose(live, args)?
        } else {
            let view = &live.view;
            let id = &args["view"];
            let supplied = id
                .get("observation_id")
                .or_else(|| id.get("id"))
                .context(VIEW)?;
            let win = &view["window"];
            ensure!(
                !view.is_null()
                    && view["id"] == *supplied
                    && id.get("window_id").is_none_or(|v| v == &win["window_id"])
                    && exact(id, win, &["pid", "hwnd"])
                    && id
                        .get("window")
                        .is_none_or(|n| same_window(win, window_id(n))
                            && exact(n, win, &["pid", "hwnd", "title", "bounds", "app"])),
                VIEW
            );
            points(args, view)?;
            let (target, token) = control(view, args)?;
            binding["target"] = token;
            for key in ["width", "height", "snapshot_id"] {
                binding[key] = view[key].clone();
            }
            details["view_id"] = view["id"].clone();
            details["target"] = target;
            details["include_screenshot"] = view["include_screenshot"].clone();
            details["include_text"] = view["include_text"].clone();
            win
        };
        ensure!(win["live"] == true && win["minimized"] == false, VIEW);
        binding["window"] = win.clone();
        details["window"] = json!({"app":win["executable"],"title":win["title"],"pid":win["pid"],
            "hwnd":win["hwnd"],"window_id":win["window_id"]});
    }
    ensure!(serde_json::to_vec(&details)?.len() <= 16384, INVALID);
    Ok(
        json!({"schema":"variant1.desktop-operation.v1","operation_id":nonce()?,"action":op,
        "details":details,"binding":binding}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_rejects_invisible_input_and_credential_markers() {
        for value in [
            "invisible\u{200b}target",
            "split\nline",
            "text\u{202e}spoof",
            "tag\u{e0061}",
            "Authorization: Bearer demo",
            "basic test",
            "password: notice",
            "https://user@localhost/",
            "API_KEY=fixture",
            "secret=placeholder",
            "api key:",
            "passcode: 0000",
        ] {
            assert!(!visible(value));
        }
        assert!(!visible(&"x".repeat(4097)));
        assert!(visible("Save changes — 保存"));
        assert!(visible("विवरण"));
    }
}
