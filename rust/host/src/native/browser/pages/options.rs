use super::{field, row, Request};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

fn can_capture(name: &str) -> bool {
    matches!(
        name,
        "navigate"
            | "read"
            | "observe"
            | "click"
            | "hover"
            | "fill"
            | "keys"
            | "select"
            | "select_page"
            | "wait"
            | "set_viewport"
            | "back"
            | "forward"
            | "reload"
    )
}

pub(super) fn parse(name: &str, args: &Value, allowed: &[&str]) -> Result<()> {
    let values = args.as_object().context("unexpected browser arguments")?;
    for (key, value) in values {
        match key.as_str() {
            "include_html" if matches!(name, "read" | "navigate") => {
                ensure!(value.is_boolean(), "Expected a boolean HTML option.");
            }
            "include_screenshot" if can_capture(name) => {
                ensure!(value.is_boolean(), "Expected a boolean screenshot option.");
            }
            "idempotency_key" if can_capture(name) => {
                ensure!(
                    value.as_str().is_some_and(|s| s.len() <= 512
                        && s.trim() == s
                        && !s.chars().any(char::is_control)),
                    "Invalid browser idempotency key."
                );
            }
            key => ensure!(allowed.contains(&key), "unexpected browser arguments"),
        }
    }
    Ok(())
}

pub(super) fn root(mut descriptor: Value) -> Value {
    for method in descriptor["methods"].as_array_mut().unwrap() {
        if can_capture(field(method, "alias")) {
            method["params"]["include_screenshot"] = json!({"type":"boolean"});
            method["params"]["idempotency_key"] = json!({"type":"string"});
        }
    }
    descriptor
}

pub(in crate::native::browser) fn methods(mut methods: Value) -> Value {
    for method in methods.as_array_mut().unwrap() {
        if can_capture(field(method, "name")) {
            method["params"].as_array_mut().unwrap().extend([
                json!({"name":"include_screenshot","type":"bool","required":false,"default":false}),
                json!({"name":"idempotency_key","type":"str","required":false,"default":""}),
            ]);
        }
    }
    methods
}

pub(super) fn page(mut base: Value, managed: bool) -> Value {
    if managed {
        base.as_array_mut().unwrap().push(json!({
            "name":"set_viewport","description":"Resize this managed tab in CSS pixels (320–3840 by 240–2160) or pass mode='auto' alone for 1280 by 800. Observe again before using elements.",
            "params":[
                {"name":"width","type":"int","required":false,"default":null},
                {"name":"height","type":"int","required":false,"default":null},
                {"name":"mode","type":"str","required":false,"default":"fixed"}
            ],"returns":"object"
        }));
    }
    if let Some(observe) = base
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|m| m["name"] == "observe")
    {
        let (flag, note) = if managed {
            ("bool", " Pass include_html=True for sanitized HTML.")
        } else {
            (
                "Literal[False]",
                " HTML is unavailable. Leave include_html=False.",
            )
        };
        observe["description"] = format!("{}{note}", field(observe, "description")).into();
        observe["params"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"include_html","type":flag,"required":false,"default":false}));
    }
    let mut list = methods(base);
    if managed {
        for method in list.as_array_mut().unwrap() {
            let note = match field(method, "name") {
                "wait" => {
                    method["description"] = "Wait for a CSS selector or the latest element.metadata['backend_ref'] on this tab (visible, hidden, attached or detached). An observed reference tracks only that node, even if a matching replacement appears. Alternatively use condition='url' with an exact loaded URL, or condition='load_state' with domcontentloaded (default), load, networkidle or commit. With no selector or condition, wait for timeout_ms. Maximum 20000 ms. Observe again after navigation.".into();
                    let params = method["params"].as_array_mut().unwrap();
                    for param in params.iter_mut() {
                        if matches!(field(param, "name"), "selector" | "state") {
                            param["required"] = false.into();
                            param["default"] = Value::Null;
                        }
                    }
                    params.extend([
                        json!({"name":"condition","type":"str","required":false,"default":null}),
                        json!({"name":"url","type":"str","required":false,"default":null}),
                        json!({"name":"backend_ref","type":"str","required":false,"default":null}),
                    ]);
                    continue;
                }
                "navigate" => {
                    " With a URL, pass include_html=True to read sanitized HTML after navigation."
                }
                _ => continue,
            };
            method["description"] = format!("{}{note}", field(method, "description")).into();
            method["params"].as_array_mut().unwrap().push(
                json!({"name":"include_html","type":"bool","required":false,"default":false}),
            );
        }
    }
    list
}

impl Request<'_> {
    async fn capture_after(&self, prior: &Value) -> Result<Value> {
        let epoch = prior["document_epoch"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("Browser document unavailable.")?;
        let mut reply = tokio::time::timeout(
            Duration::from_secs(5),
            self.command(
                json!({"action":"screenshot","tab_id":prior["tab_id"],"document_epoch":epoch}),
            ),
        )
        .await??;
        let chat = &self.call.chat_id;
        let current = row(chat, reply.get("target").unwrap_or(&reply["state"]))?;
        for key in ["target", "state"] {
            if let Some(value) = reply.get(key) {
                let source = row(chat, value)?;
                ensure!(
                    ["tab_id", "url", "document_epoch"]
                        .iter()
                        .all(|k| source[*k] == prior[*k]),
                    "Browser document changed during capture."
                );
            }
        }
        let mut capture = json!({});
        self.capture(&mut reply, prior, &current, &mut capture)
            .await?;
        Ok(capture)
    }

    pub(super) async fn attach_capture(&self, view: &mut Value) {
        let observation = view["schema"] == "variant1.browser-observation-result.v1";
        let image = match self.capture_after(&view["target"]).await {
            Ok(mut capture) => {
                if observation {
                    view["snapshot"]["screenshot_artifact_ref"] = capture["artifact"]["ref"].take();
                }
                capture["image"].take()
            }
            Err(_) => {
                json!({"status":"unavailable","error":"The page screenshot was not confirmed."})
            }
        };
        if observation {
            if image["status"] == "unavailable" {
                view["screenshot"] = image;
            } else {
                view["image"] = image;
            }
        } else {
            view["result"]["screenshot"] = image;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_is_offered_only_on_verified_managed_handles() -> Result<()> {
        assert_eq!(page(json!([]), false), json!([]));
        let managed = page(json!([]), true);
        assert_eq!(managed[0]["name"], "set_viewport");
        let names: Vec<_> = managed[0]["params"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| field(p, "name"))
            .collect();
        assert_eq!(
            names,
            [
                "width",
                "height",
                "mode",
                "include_screenshot",
                "idempotency_key"
            ]
        );
        let allowed = &["width", "height", "mode"];
        parse(
            "set_viewport",
            &json!({"mode":"auto","include_screenshot":true}),
            allowed,
        )?;
        for invalid in [
            json!({"mode":"auto","tab_id":"another"}),
            json!({"width":500,"height":500,"include_html":true}),
            json!({"mode":"auto","include_screenshot":1}),
        ] {
            assert!(parse("set_viewport", &invalid, allowed).is_err());
        }
        Ok(())
    }

    #[test]
    fn wait_extensions_preserve_existing_positions_only_on_managed_pages() {
        let base = json!([{"name":"wait","params":[
            {"name":"selector","required":true},
            {"name":"state","required":false,"default":"visible"},
            {"name":"timeout_ms","required":false,"default":5000}
        ]}]);
        let other = page(base.clone(), false);
        assert_eq!(other, methods(base.clone()));
        assert_eq!(other[0]["params"][0]["required"], true);
        let managed = page(base, true);
        let params = managed[0]["params"].as_array().unwrap();
        assert_eq!(
            params.iter().map(|p| field(p, "name")).collect::<Vec<_>>(),
            [
                "selector",
                "state",
                "timeout_ms",
                "include_screenshot",
                "idempotency_key",
                "condition",
                "url",
                "backend_ref"
            ]
        );
        assert!(params.iter().all(|p| p["required"] == false));
        assert!(params[0]["default"].is_null() && params[1]["default"].is_null());
    }

    #[test]
    fn managed_options_are_additive_and_only_for_reads_or_url_navigation() -> Result<()> {
        let root = super::super::descriptor();
        assert_eq!(root["schema_revision"], "variant1.browser.native.v6");
        assert_eq!(
            root["handler_revision"],
            "variant1.browser.native-handler.v6"
        );
        for method in root["methods"].as_array().unwrap() {
            let offered = matches!(field(method, "alias"), "read" | "navigate");
            assert_eq!(method["params"].get("include_html").is_some(), offered);
            assert_eq!(
                field(method, "signature").contains("include_html=False, include_screenshot=False"),
                offered
            );
        }
        let base = super::super::PAGE.clone();
        let baseline = methods(base.clone());
        let other = page(base.clone(), false);
        let managed = page(base, true);
        for (index, old) in baseline.as_array().unwrap().iter().enumerate() {
            let previous = old["params"].as_array().unwrap();
            let current = managed[index]["params"].as_array().unwrap();
            if old["name"] == "observe" {
                for (list, flag) in [(&managed, "bool"), (&other, "Literal[False]")] {
                    let params = list[index]["params"].as_array().unwrap();
                    assert_eq!(params.len(), previous.len() + 1);
                    assert_eq!(params[..2], previous[..2]);
                    assert_eq!(params[2]["name"], "include_html");
                    assert_eq!(params[2]["type"], flag);
                    assert_eq!(params[2]["default"], false);
                    assert_eq!(params[3]["name"], "include_screenshot");
                    assert_eq!(params[3..], previous[2..]);
                }
                continue;
            }
            assert_eq!(&other[index], old);
            assert!(current.starts_with(previous));
            if old["name"] == "navigate" {
                assert_eq!(current.len(), previous.len() + 1);
                assert_eq!(current.last().unwrap()["name"], "include_html");
                assert_eq!(current.last().unwrap()["default"], false);
            } else {
                assert_eq!(current, previous);
            }
        }
        for name in ["navigate", "read"] {
            parse(name, &json!({"include_html":true}), &[])?;
            assert!(parse(name, &json!({"include_html":"true"}), &[]).is_err());
        }
        for name in [
            "select_page",
            "back",
            "reload",
            "click",
            "fill",
            "screenshot",
            "new_page",
        ] {
            assert!(parse(name, &json!({"include_html":true}), &[]).is_err());
        }
        Ok(())
    }
}
