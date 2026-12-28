use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::LazyLock;

const VIEW: &str = "variant1.desktop-view-result.v2";
const MAX_TEXT: usize = 64 * 1024;
const MAX_REFERENCE: usize = 4096;

static COMPUTER: LazyLock<Value> = LazyLock::new(|| {
    let methods = json!([
        {"name":"list_windows","signature":"list_windows(query=None)",
         "description":"List currently open targetable windows.",
         "effect_class":"read","parallel_safe":true,"touches_desktop":false,
         "params":{
            "query":{"type":"string","required":false}
         }},
        {"name":"focus","signature":"focus(name=None, window=None)",
         "description":"Verify that one returned window or unambiguous title match is already in the foreground and return its view. Does not activate a window or switch apps.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "name":{"type":"string","required":false},
            "window":{"type":"any","required":false}
         }},
        {"name":"observe","signature":"observe(window=None, include_screenshot=None, include_text=None)",
         "description":"Capture a fresh point-in-time view of one window. When a screenshot is included, view.image.save(path) exports the original image and view.image.read_bytes() returns bytes; image.size is a count.",
         "effect_class":"read","parallel_safe":false,"touches_desktop":true,
         "params":{
            "window":{"type":"any","required":false},
            "include_screenshot":{"type":"boolean","required":false},
            "include_text":{"type":"boolean","required":false,"desc":"Set true to populate view.controls. Default false omits text controls."}
         }},
        {"name":"click","signature":"click(view, target=None, x=None, y=None, button=None, count=None, action=None)",
         "description":"Click a control or view-relative point and return the resulting view for the next action. Use a control from view.controls, its raw id/element_ref, or exact name as target; omit x/y when using target. Set action only for an explicit semantic control operation.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "target":{"type":"any","required":false},
            "x":{"type":"integer","required":false},
            "y":{"type":"integer","required":false},
            "button":{"type":"string","required":false,"enum":["left","right","middle"]},
            "count":{"type":"integer","required":false,"minimum":1,"maximum":2},
            "action":{"type":"string","required":false,"enum":["invoke","select","toggle","expand","collapse","scroll_into_view"]}
         }},
        {"name":"type_text","signature":"type_text(view, text)",
         "description":"Type literal text into the focused control and return the resulting view for the next action.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "text":{"type":"string","required":true}
         }},
        {"name":"press_key","signature":"press_key(view, keys)",
         "description":"Press one key or key chord and return the resulting view for the next action.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "keys":{"type":"any","required":true,"desc":"One key/chord such as ENTER, CTRL+O or WIN+R, or a sequence of named keys. Unknown key/chord names are rejected; use type_text for literal text."}
         }},
        {"name":"set_value","signature":"set_value(view, target, value)",
         "description":"Replace one editable control value and return the resulting view for the next action.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "target":{"type":"any","required":true},
            "value":{"type":"string","required":true}
         }},
        {"name":"scroll","signature":"scroll(view, x, y, delta)",
         "description":"Scroll vertically from one view-relative point and return the resulting view for the next action. Positive delta scrolls down; negative scrolls up.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "x":{"type":"integer","required":true},
            "y":{"type":"integer","required":true},
            "delta":{"type":"integer","required":true,"desc":"Nonzero signed strength: 100 units per wheel notch, rounded down in magnitude, minimum 1 and maximum 20 notches per call. OS settings determine lines per notch."}
         }},
        {"name":"drag","signature":"drag(view, from_x, from_y, to_x, to_y)",
         "description":"Drag between two view-relative points and return the resulting view for the next action.",
         "effect_class":"external_side_effect","parallel_safe":false,"touches_desktop":true,
         "params":{
            "view":{"type":"any","required":true},
            "from_x":{"type":"integer","required":true},
            "from_y":{"type":"integer","required":true},
            "to_x":{"type":"integer","required":true},
            "to_y":{"type":"integer","required":true}
         }}
    ]);
    let rows = methods.as_array().unwrap();
    let operations: Vec<_> = rows.iter().map(|row| &row["name"]).collect();
    let mut params = json!({"operation":{"type":"string","required":true,"enum":operations}});
    for method in rows {
        for (name, spec) in method["params"].as_object().unwrap() {
            params[name] = spec.clone();
            params[name]["required"] = false.into();
        }
    }
    json!({
        "alias":"computer","category_id":"explore","effect_class":"external_side_effect",
        "schema_revision":"variant1.computer.v5","handler_revision":"variant1.computer-handler.v5",
        "touches_desktop":true,"may_return_secrets":true,"parallel_safe":false,"idempotency":"none",
        "description":"Observe and control one exact window; every action returns the resulting view for the next action. input_sent reports delivery; inspect the returned view and action_status to verify the requested change.",
        "signature":"computer(operation, query=None, name=None, window=None, include_screenshot=None, include_text=None, view=None, target=None, x=None, y=None, button=None, count=None, action=None, text=None, keys=None, value=None, delta=None, from_x=None, from_y=None, to_x=None, to_y=None)",
        "params":params,"methods":methods
    })
});

pub(super) fn descriptor() -> Value {
    COMPUTER.clone()
}

fn reference(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= MAX_REFERENCE
    })
}

fn consistent(value: &Value, key: &str, alias: &str) -> bool {
    !matches!((value.get(key), value.get(alias)), (Some(a), Some(b)) if a != b)
}

fn bounds(value: &Value) -> bool {
    value.is_null()
        || value
            .as_array()
            .is_some_and(|v| v.len() == 4 && v.iter().all(Value::is_i64))
}

fn window_id(row: &Value) -> Option<&Value> {
    let fields = row.as_object()?;
    if !consistent(row, "window_id", "id")
        || !fields.iter().all(|(name, value)| match name.as_str() {
            "window_id" => reference(value),
            "id" => reference(value) || value.as_u64().is_some_and(|id| id != 0),
            "hwnd" | "pid" => value.is_u64(),
            "app" | "title" => value.is_string(),
            "bounds" => bounds(value),
            "foreground" | "minimized" | "live" => value.is_boolean(),
            _ => false,
        })
    {
        return None;
    }
    row.get("window_id")
        .or_else(|| row.get("id"))
        .or_else(|| row.get("hwnd").filter(|v| v.as_u64() != Some(0)))
}

fn view_window(view: &Value) -> Option<&Value> {
    let fields = view.as_object()?;
    if !fields.iter().all(|(name, value)| match name.as_str() {
        "schema" => value == VIEW,
        "window" => value.is_object(),
        "window_id" => reference(value),
        "pid" | "hwnd" => value.is_u64() && view["window"].get(name).is_none_or(|v| v == value),
        "id" | "observation_id" => value.is_null() || reference(value),
        "text_included" | "screenshot_included" | "fresh_observation_required" => {
            value.is_boolean()
        }
        "controls" => value
            .as_array()
            .is_some_and(|a| a.len() <= 400 && a.iter().all(Value::is_object)),
        "screenshot" => value.is_null() || value.is_object(),
        "coordinate_space" => matches!(value.as_str(), Some("window" | "screenshot")),
        "image" | "control_page" | "action" => value.is_object(),
        "input_sent" => value.is_null() || value.is_boolean(),
        "action_error" => value.is_null() || value.is_string(),
        "mode" | "title" | "controls_hint" | "action_status" | "observation_status"
        | "observation_error" | "screenshot_error" | "image_export_error" => value.is_string(),
        _ => false,
    }) {
        return None;
    }
    let id = view.get("window_id");
    if let Some(record) = view.get("window") {
        let nested = window_id(record)?;
        if id.is_some_and(|id| id != nested) {
            return None;
        }
        return Some(nested);
    }
    id.filter(|s| reference(s))
}

fn window(value: &Value) -> bool {
    if value.get("schema").is_some() || value.get("window").is_some() {
        return view_window(value).is_some();
    }
    reference(value) || value.as_u64().is_some_and(|id| id != 0) || window_id(value).is_some()
}

fn action_view(value: &Value) -> bool {
    value["schema"] == VIEW
        && consistent(value, "observation_id", "id")
        && value
            .get("observation_id")
            .or_else(|| value.get("id"))
            .is_some_and(reference)
        && view_window(value).is_some_and(reference)
        && value["fresh_observation_required"] != true
}

fn literal(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() <= MAX_TEXT && !s.contains('\0'))
}

fn target(value: &Value, view: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return reference(value) || value.is_u64();
    };
    if !consistent(value, "ref", "element_ref") || !consistent(value, "id", "backend_key") {
        return false;
    }
    let mut selector = false;
    for (key, v) in fields {
        let valid = match key.as_str() {
            "ref" | "element_ref" => reference(v),
            "id" if v.is_null() => continue,
            "id" | "backend_key" => v.is_u64() || reference(v),
            "role" | "name" | "provenance" | "text" | "value" => {
                let content = matches!(key.as_str(), "text" | "value");
                if content && v.is_null() {
                    continue;
                }
                let Some(text) = v.as_str() else { return false };
                if !literal(v) || !content && text.chars().count() > MAX_REFERENCE {
                    return false;
                }
                if text.trim().is_empty() {
                    continue;
                }
                true
            }
            "actionable" => v.is_boolean(),
            "window_id" if view_window(view) == Some(v) => continue,
            "window_generation" if v.is_u64() => continue,
            "offscreen" if v.is_null() || v.is_boolean() => continue,
            "bounds" if bounds(v) => continue,
            "state" if v.is_null() || v.is_string() => continue,
            _ => false,
        };
        if !valid {
            return false;
        }
        selector = true;
    }
    selector
}

fn modifier(name: &str) -> u8 {
    match name {
        "ctrl" | "control" => 1,
        "shift" => 2,
        "alt" | "option" => 4,
        "cmd" | "command" | "win" | "windows" | "meta" | "super" => 8,
        _ => 0,
    }
}

fn key(name: &str) -> bool {
    name.len() == 1 && name.as_bytes()[0].is_ascii_graphic() && name != "+"
        || modifier(name) != 0
        || matches!(
            name,
            "enter"
                | "return"
                | "tab"
                | "space"
                | "esc"
                | "escape"
                | "backspace"
                | "delete"
                | "del"
                | "insert"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "left"
                | "right"
                | "up"
                | "down"
                | "arrowleft"
                | "arrowright"
                | "arrowup"
                | "arrowdown"
                | "capslock"
                | "numlock"
                | "scrolllock"
                | "printscreen"
                | "pause"
        )
        || name.strip_prefix('f').is_some_and(|n| {
            !n.starts_with('0')
                && n.bytes().all(|c| c.is_ascii_digit())
                && n.parse::<u8>().is_ok_and(|v| (1..=24).contains(&v))
        })
}

fn keys(value: &Value) -> bool {
    if let Some(items) = value.as_array() {
        return (1..=16).contains(&items.len())
            && items.iter().all(|item| {
                item.as_str()
                    .is_some_and(|s| s.len() <= 32 && key(&s.to_ascii_lowercase()))
            });
    }
    let Some(raw) = value.as_str().filter(|s| s.len() <= 128) else {
        return false;
    };
    let name = raw.to_ascii_lowercase();
    let mut parts = name.split('+');
    let last = parts.next_back().unwrap();
    let mut used = 0;
    for part in parts {
        let bit = modifier(part);
        if bit == 0 || used & bit != 0 {
            return false;
        }
        used |= bit;
    }
    key(last) && (used == 0 || modifier(last) == 0)
}

fn valid(name: &str, spec: &Value, value: &Value, view: &Value) -> bool {
    if let Some(options) = spec["enum"].as_array() {
        return options.contains(value);
    }
    match name {
        "name" => reference(value),
        "query" => value
            .as_str()
            .is_some_and(|s| !s.contains('\0') && s.chars().count() <= MAX_REFERENCE),
        "text" => literal(value) && value != "",
        "value" => literal(value),
        "window" => window(value),
        "view" => action_view(value),
        "target" => target(value, view),
        "keys" => keys(value),
        "include_screenshot" | "include_text" => value.is_boolean(),
        "count" => matches!(value.as_u64(), Some(1 | 2)),
        "delta" => value
            .as_i64()
            .is_some_and(|v| v != 0 && v.unsigned_abs() <= i32::MAX as u64),
        "x" | "y" | "from_x" | "from_y" | "to_x" | "to_y" => {
            value.as_u64().is_some_and(|v| v <= i32::MAX as u64)
        }
        _ => false,
    }
}

pub(super) fn validate(args: &Value) -> Result<()> {
    let fields = args
        .as_object()
        .context("computer arguments must be an object")?;
    let operation = args["operation"]
        .as_str()
        .context("missing computer operation")?;
    let method = COMPUTER["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == operation)
        .context("unknown computer operation")?;
    let params = method["params"].as_object().unwrap();
    ensure!(
        fields
            .keys()
            .all(|key| key == "operation" || params.contains_key(key)),
        "unexpected argument for computer.{operation}"
    );
    for (name, spec) in params {
        match args.get(name) {
            Some(value) => ensure!(
                valid(name, spec, value, &args["view"]),
                "invalid {name} for computer.{operation}"
            ),
            None => ensure!(
                spec["required"] != true,
                "computer.{operation} needs {name}"
            ),
        }
    }
    let has = |name| fields.contains_key(name);
    if operation == "focus" {
        ensure!(
            !has("name") || !has("window"),
            "computer.focus accepts either name or window"
        );
    }
    if operation == "click" {
        ensure!(
            has("x") == has("y") && has("target") != has("x"),
            "computer.click needs either target or both x and y"
        );
        if has("action") {
            ensure!(
                has("target"),
                "computer.click semantic action needs a target"
            );
            ensure!(
                !has("button") && !has("count"),
                "computer.click semantic action does not accept button or count"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Value {
        json!({"schema":VIEW,"id":"observed","observation_id":"observed","window_id":"demo","title":"Demo",
            "window":{"window_id":"demo","app":"editor","title":"Demo","hwnd":123,"pid":41,
                "bounds":[-100,120,700,720],"foreground":true,"minimized":false,"live":true},
            "hwnd":123,"pid":41,"mode":"uia","text_included":true,"screenshot_included":true,
            "screenshot":{"width":800,"height":600,"id":"observed"},"coordinate_space":"screenshot",
            "image":{"service":"artifacts","kind":"blob","id":"opaque","generation":1,"revision":1},
            "controls":[{"id":0,"ref":"element:1","name":"Save","role":"Button","state":null,
                "text":null,"value":null,"actionable":true,"offscreen":false,"bounds":[30,45,90,60]}],
            "control_page":{"returned":1,"total":1,"has_more":false}})
    }

    fn action(name: &str, args: Value) -> Result<()> {
        let mut call = args;
        call["operation"] = name.into();
        call["view"] = view();
        validate(&call)
    }

    #[test]
    fn python_slot_preserves_parameter_order_and_effects() {
        let slot = descriptor();
        assert_eq!(slot["alias"], "computer");
        assert_eq!(slot["category_id"], "explore");
        assert_eq!(
            slot["params"]["operation"]["enum"],
            json!([
                "list_windows",
                "focus",
                "observe",
                "click",
                "type_text",
                "press_key",
                "set_value",
                "scroll",
                "drag"
            ])
        );
        let methods = slot["methods"].as_array().unwrap();
        assert_eq!(
            methods[3]["signature"],
            "click(view, target=None, x=None, y=None, button=None, count=None, action=None)"
        );
        assert_eq!(
            methods[8]["signature"],
            "drag(view, from_x, from_y, to_x, to_y)"
        );
        for row in methods {
            let op = row["name"].as_str().unwrap();
            assert_eq!(
                row["effect_class"] == "read",
                matches!(op, "list_windows" | "observe")
            );
            assert_eq!(row["parallel_safe"], op == "list_windows");
            assert_eq!(row["touches_desktop"], op != "list_windows");
            let mut args = json!({"operation":op});
            for (key, spec) in row["params"].as_object().unwrap() {
                assert_eq!(slot["params"][key]["required"], false);
                args[key] = Value::Null;
                assert!(validate(&args).is_err());
                args.as_object_mut().unwrap().remove(key);
                assert_eq!(spec["type"], slot["params"][key]["type"]);
            }
        }
    }

    #[test]
    fn all_operations_accept_native_worker_arguments() -> Result<()> {
        validate(&json!({"operation":"list_windows","query":"Editor"}))?;
        for op in ["focus", "observe"] {
            validate(&json!({"operation":op}))?;
            for window in [json!(123), json!("demo"), view()["window"].clone(), view()] {
                validate(&json!({"operation":op,"window":window}))?;
            }
        }
        validate(&json!({"operation":"focus","name":"Demo"}))?;
        validate(&json!({"operation":"observe","include_screenshot":false,"include_text":true}))?;
        action("click", json!({"x":0,"y":0,"button":"middle","count":2}))?;
        for op in [
            "invoke",
            "select",
            "toggle",
            "expand",
            "collapse",
            "scroll_into_view",
        ] {
            action("click", json!({"target":view()["controls"][0],"action":op}))?;
        }
        action("click", json!({"target":"Save","button":"right"}))?;
        action(
            "click",
            json!({"target":{"window_id":"demo","element_ref":"button"}}),
        )?;
        action("type_text", json!({"text":" Δ\nअ "}))?;
        action("set_value", json!({"target":0,"value":""}))?;
        for keys in [
            json!("ENTER"),
            json!("ctrl+w"),
            json!("WIN+R"),
            json!("Ctrl+Alt+F1"),
            json!(["Command", "Shift", "P"]),
        ] {
            action("press_key", json!({"keys":keys}))?;
        }
        action("scroll", json!({"x":10,"y":20,"delta":-1}))?;
        action("drag", json!({"from_x":0,"from_y":2,"to_x":100,"to_y":200}))
    }

    #[test]
    fn rejects_unknown_inputs_and_stale_or_conflicting_identity() {
        for invalid in [
            Value::Null,
            json!({}),
            json!({"operation":"list"}),
            json!({"operation":"list_windows","script":"bad"}),
            json!({"operation":"observe","include_text":1}),
            json!({"operation":"observe","window":{"title":"ambiguous"}}),
            json!({"operation":"focus","name":"Demo","window":"demo"}),
            json!({"operation":"focus","name":" "}),
            json!({"operation":"focus","window":true}),
            json!({"operation":"focus","window":"a".repeat(MAX_REFERENCE+1)}),
            json!({"operation":"type_text","text":"hello"}),
            json!({"operation":"click","view":"observed","target":"Save"}),
        ] {
            assert!(validate(&invalid).is_err());
        }
        for (key, replacement) in [
            ("schema", json!("v1")),
            ("id", json!("other")),
            ("window_id", json!("other")),
            ("hwnd", json!(124)),
            ("pid", json!(42)),
            ("fresh_observation_required", json!(true)),
            ("observation_id", Value::Null),
        ] {
            let mut v = view();
            v[key] = replacement;
            assert!(validate(&json!({"operation":"click","view":v,"target":0})).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_or_incomplete_clicks() {
        for args in [
            json!({}),
            json!({"x":1}),
            json!({"y":2}),
            json!({"target":1,"x":0,"y":2}),
            json!({"target":"Save","button":"wheel"}),
            json!({"target":1,"count":3}),
            json!({"target":"Save","action":"invoke","button":"left"}),
            json!({"target":1,"action":"invoke","count":1}),
            json!({"x":1,"y":2,"action":"invoke"}),
            json!({"target":1,"action":"right_click"}),
        ] {
            assert!(action("click", args).is_err());
        }
        for target in [
            json!({}),
            json!(false),
            json!(" "),
            json!({"id":0,"window_id":"another"}),
            json!({"id":1,"backend_key":2}),
            json!({"ref":"a","element_ref":"b"}),
            json!({"id":1,"command":"bad"}),
        ] {
            assert!(action("click", json!({"target":target})).is_err());
        }
    }

    #[test]
    fn enforces_text_key_and_point_limits_without_coercion() {
        for bad in [
            json!(""),
            json!("CTRL++A"),
            json!("ctrl+Control+o"),
            json!("Ctrl+unknown"),
            json!("enter\nenter"),
            json!("a+b"),
            json!("F25"),
            json!([]),
            json!([false]),
            json!(["CTRL+O"]),
            json!(vec!["tab"; 17]),
        ] {
            assert!(action("press_key", json!({"keys":bad})).is_err());
        }
        for bad in [
            json!(null),
            json!(true),
            json!("\u{0000}"),
            json!("a".repeat(MAX_TEXT + 1)),
        ] {
            assert!(action("type_text", json!({"text":bad})).is_err());
            assert!(action("set_value", json!({"target":0,"value":bad})).is_err());
        }
        for x in [
            json!(-1),
            json!(1.5),
            json!("1"),
            json!(true),
            json!(u64::MAX),
        ] {
            assert!(action("click", json!({"x":x,"y":1})).is_err());
        }
        assert!(action("scroll", json!({"x":1,"y":2,"delta":0})).is_err());
        assert!(action("drag", json!({"from_x":1,"from_y":2,"to_x":3})).is_err());
        assert!(action("set_value", json!({"value":"a"})).is_err());
    }
}
