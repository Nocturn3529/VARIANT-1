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
            | "fill"
            | "keys"
            | "select"
            | "select_page"
            | "wait"
            | "back"
            | "forward"
            | "reload"
    )
}

pub(super) fn parse(name: &str, args: &Value, allowed: &[&str]) -> Result<()> {
    let values = args.as_object().context("unexpected browser arguments")?;
    for (key, value) in values {
        match key.as_str() {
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
