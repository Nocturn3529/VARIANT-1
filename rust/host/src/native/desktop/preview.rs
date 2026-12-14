use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use variant1_kernel_supervisor::bridge::canonicalize;
use variant1_runtime::computer::Computer;

pub(super) struct Owner<'a> {
    pub chat: &'a str,
    pub run: &'a str,
    pub admission: &'a str,
    pub generation: u64,
    pub workspace_revision: u64,
}

const INVALID: &str = "Desktop review is incomplete or contains private data.";

fn exact(row: &Value, keys: &[&str]) -> bool {
    row.as_object().is_some_and(|fields| {
        fields.len() == keys.len() && keys.iter().all(|k| fields.contains_key(*k))
    })
}

fn visible(value: &Value) -> bool {
    value.as_str().is_some_and(Computer::visible)
}

fn identity(value: &Value) -> bool {
    visible(value) && value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn positive(value: &Value) -> bool {
    value.as_u64().is_some_and(|v| v > 0)
}

fn input(action: &str, fields: &Value) -> bool {
    let permitted: &[&str] = match action {
        "list_windows" => &["query"],
        "focus" | "observe" => &[],
        "click" => &["action", "button", "count", "x", "y"],
        "type_text" => &["text"],
        "press_key" => &["keys"],
        "set_value" => &["value"],
        "scroll" => &["x", "y", "delta"],
        "drag" => &["from_x", "from_y", "to_x", "to_y"],
        _ => return false,
    };
    fields.as_object().is_some_and(|rows| {
        if !matches!(action, "list_windows" | "click") && rows.len() != permitted.len() {
            return false;
        }
        rows.iter().all(|(name, value)| {
            permitted.contains(&name.as_str())
                && match name.as_str() {
                    "count" => matches!(value.as_u64(), Some(1 | 2)),
                    "x" | "y" | "from_x" | "from_y" | "to_x" | "to_y" => value.as_u64().is_some(),
                    "delta" => value
                        .as_i64()
                        .is_some_and(|v| v != 0 && i32::try_from(v).is_ok()),
                    "keys" => {
                        identity(value)
                            || value
                                .as_array()
                                .is_some_and(|v| !v.is_empty() && v.iter().all(identity))
                    }
                    _ => visible(value),
                }
        })
    })
}

fn details(action: &str, d: &Value) -> bool {
    let window = &d["window"];
    let target = &d["target"];
    if !exact(
        d,
        &[
            "window",
            "target",
            "view_id",
            "include_screenshot",
            "include_text",
            "input",
        ],
    ) || !d["include_text"].is_boolean()
        || !d["include_screenshot"].is_boolean()
        || !input(action, &d["input"])
    {
        return false;
    }
    if action == "list_windows" {
        return window.is_null()
            && target.is_null()
            && d["view_id"].is_null()
            && d["include_text"] == false
            && d["include_screenshot"] == false;
    }
    if !exact(window, &["window_id", "pid", "hwnd", "title", "app"])
        || !identity(&window["window_id"])
        || !identity(&window["app"])
        || !visible(&window["title"])
        || !positive(&window["pid"])
        || !positive(&window["hwnd"])
    {
        return false;
    }
    if matches!(action, "focus" | "observe") {
        return d["view_id"].is_null() && target.is_null();
    }
    if !identity(&d["view_id"]) {
        return false;
    }
    if !target.is_null() {
        return matches!(action, "click" | "set_value")
            && exact(target, &["ref", "name", "role"])
            && identity(&target["ref"])
            && visible(&target["name"])
            && visible(&target["role"])
            && d["input"].get("x").is_none()
            && d["input"].get("y").is_none();
    }
    action != "set_value"
        && (action != "click" || exact(&d["input"], &["x", "y", "button", "count"]))
}

pub(super) fn make(request: &Value, owner: Owner<'_>) -> Result<Value> {
    let action = request["action"].as_str().unwrap_or_default();
    ensure!(
        exact(
            request,
            &["schema", "operation_id", "action", "details", "binding"]
        ) && request["schema"] == "variant1.desktop-operation.v1"
            && identity(&request["operation_id"])
            && request["binding"].is_object()
            && details(action, &request["details"])
            && serde_json::to_vec(&request["details"])?.len() <= 16384,
        INVALID
    );
    let mut preview = json!({
        "schema":"variant1.desktop-review.v1",
        "approval_id":format!("desktop_{}",crate::secret()?),
        "operation_id":request["operation_id"], "action":action,
        "chat_id":owner.chat,"run_id":owner.run,"admission_id":owner.admission,
        "kernel_generation":owner.generation,"workspace_revision":owner.workspace_revision,
        "details":request["details"],"complete":true
    });
    canonicalize(&mut preview)?;
    let digest = Sha256::digest(serde_json::to_vec(&preview)?);
    preview["preview_digest"] = format!("{digest:x}").into();
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> Owner<'static> {
        Owner {
            chat: "a",
            run: "run",
            admission: "ticket",
            generation: 42,
            workspace_revision: 0,
        }
    }

    fn request() -> Value {
        json!({"schema":"variant1.desktop-operation.v1","operation_id":"test","action":"type_text",
            "details":{"window":{"app":"Notes","title":"Demo","window_id":"sample","pid":3,"hwnd":22},
            "view_id":"snap","target":null,"include_screenshot":false,"include_text":true,
            "input":{"text":"hello 東京!"}},"binding":{"private":"driver-only"}})
    }

    #[test]
    fn review_contains_the_exact_input_and_no_driver_binding() -> Result<()> {
        let req = request();
        let mut preview = make(&req, owner())?;
        assert_eq!(preview["details"], req["details"]);
        assert_ne!(preview["approval_id"], make(&req, owner())?["approval_id"]);
        assert!(!preview.to_string().contains("driver-only"));
        assert!(preview.get("binding").is_none());
        let digest = preview
            .as_object_mut()
            .unwrap()
            .remove("preview_digest")
            .unwrap();
        canonicalize(&mut preview)?;
        assert_eq!(
            digest,
            format!("{:x}", Sha256::digest(serde_json::to_vec(&preview)?))
        );
        Ok(())
    }

    #[test]
    fn rejects_hidden_text_secrets_and_partial_or_unexpected_fields() {
        for text in [
            "invisible\u{200b}text",
            "password=fixture",
            "a\u{202e}b",
            "a\nb",
            &"x".repeat(4097),
        ] {
            let mut req = request();
            req["details"]["input"]["text"] = text.into();
            assert!(make(&req, owner()).is_err());
        }
        for key in [
            "window",
            "input",
            "target",
            "view_id",
            "include_screenshot",
            "include_text",
        ] {
            let mut req = request();
            req["details"].as_object_mut().unwrap().remove(key);
            assert!(make(&req, owner()).is_err());
        }
        let mut req = request();
        req["details"]["input"]["query"] = "unexpected".into();
        assert!(make(&req, owner()).is_err());
        let mut req = request();
        req["details"]["window"]["secret"] = "unexpected".into();
        assert!(make(&req, owner()).is_err());
        let mut req = request();
        req["details"]["data_b64"] = "unexpected".into();
        assert!(make(&req, owner()).is_err());
    }
}
