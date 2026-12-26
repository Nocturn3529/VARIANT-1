use super::{exact_keys, field, Request};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

const STALE: &str = "Stale browser handle. Read the page again.";

fn identity<'a>(h: &'a Value, kind: &str, generation: u64) -> Result<&'a str> {
    exact_keys(h, &["service", "kind", "id", "generation", "revision"])?;
    ensure!(
        h["service"] == "browser"
            && h["kind"] == kind
            && h["generation"] == generation
            && h["revision"]
                .as_u64()
                .is_some_and(|r| if kind == "element" {
                    (1..=1 << 52).contains(&r)
                } else {
                    r == 1
                }),
        STALE
    );
    identifier(&h["id"])
}

fn identifier(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|id| {
            !id.is_empty()
                && id.trim() == *id
                && id.len() <= 1024
                && !id.chars().any(char::is_control)
        })
        .context(STALE)
}

pub(super) fn read_command(args: &Value) -> Result<Value> {
    let max = args
        .get("max_chars")
        .map_or(Some(200000), Value::as_u64)
        .filter(|n| (1..=200000).contains(n))
        .context("invalid browser read limit")?;
    let mut command = json!({"action":"read","max_chars":max});
    if args["include_html"] == true {
        command["include_html"] = true.into();
    }
    if let Some(limit) = args.get("max_elements") {
        ensure!(
            limit.as_u64().is_some_and(|n| n <= 1000),
            "invalid browser element limit"
        );
        command["max_elements"] = limit.clone();
    }
    Ok(command)
}

impl Request<'_> {
    pub(in crate::native::browser) fn element_handle(&self) -> &Value {
        let args = &self.call.args;
        if self.call.alias == "browser" {
            &args["target"]
        } else if args["handle"]["kind"] == "page"
            && matches!(field(args, "method"), "fill" | "select")
        {
            &args["arguments"]["element"]
        } else {
            &args["handle"]
        }
    }

    fn element_tab(&self) -> Result<&str> {
        let id = identity(self.element_handle(), "element", self.generation)?;
        Ok(super::super::elements::split(id)?.0)
    }

    fn bound_target(&self) -> Result<&str> {
        let args = &self.call.args;
        // The optional polymorphic target accepts page handles and string IDs.
        // Python positional callers use None to skip it before later options.
        let target = args.get("target_id").filter(|value| !value.is_null());
        match (target, args.get("tab_id")) {
            (Some(_), Some(_)) => bail!("Specify only one browser target."),
            (Some(value), None) if value.is_object() => identity(value, "page", self.generation),
            (Some(value), None) | (None, Some(value)) => identifier(value),
            (None, None) => Ok(""),
        }
    }

    fn navigation_constraints(&self, args: &Value) -> Result<()> {
        let (persistent, headless) = match &self.binding {
            None => (Some(false), Some(false)),
            Some(binding) if matches!(self.kind(), "managed" | "personal") => {
                (Some(true), Some(binding.selection["headed"] == false))
            }
            _ => (None, None),
        };
        ensure!(
            args.get("profile_id").is_none_or(|id| id == self.profile_id())
                && args.get("profile_name").is_none_or(|name| name == "")
                && args.get("persistent_profile").is_none_or(|p| persistent.is_some_and(|v| p == v))
                && args.get("headless").is_none_or(|h| headless.is_some_and(|v| h == v))
                && args.get("metadata").is_none_or(|m| m.as_object().is_some_and(|m| m.is_empty())),
            "The current browser cannot verify these navigation options. Check the selected session."
        );
        Ok(())
    }

    pub(super) fn operation(&self) -> Result<(&str, &str, &Value)> {
        let args = &self.call.args;
        if self.call.alias == "browser" {
            let name = field(args, "operation");
            let allowed: &[&str] = match name {
                "navigate" => &[
                    "operation",
                    "tab_id",
                    "url",
                    "target_id",
                    "session_id",
                    "kind",
                    "profile_id",
                    "profile_name",
                    "persistent_profile",
                    "headless",
                    "metadata",
                    "max_chars",
                    "max_elements",
                ],
                "new_page" => &["operation", "url"],
                "read" => &[
                    "operation",
                    "tab_id",
                    "target_id",
                    "session_id",
                    "max_chars",
                    "max_elements",
                ],
                "screenshot" => &["operation", "tab_id", "target_id", "session_id"],
                "click" => &["operation", "target", "session_id", "force"],
                "fill" => &["operation", "target", "text", "session_id"],
                "tabs" => &["operation"],
                _ => bail!("unknown browser operation"),
            };
            if name == "click" {
                ensure!(
                    args.get("force").is_none_or(|force| force == false)
                        && ["position", "timeout_ms", "timeout"]
                            .iter()
                            .all(|key| args.get(*key).is_none()),
                    "Click the observed element without force, position or timeout overrides."
                );
            }
            super::options::parse(name, args, allowed)?;
            if name == "navigate" {
                self.navigation_constraints(args)?;
            }
            ensure!(
                args.get("session_id")
                    .is_none_or(|s| s == self.session_id().as_str())
                    && args.get("kind").is_none_or(|k| k == self.kind()),
                "The requested browser session does not match this chat."
            );
            let id = if matches!(name, "click" | "fill") {
                self.element_tab()?
            } else {
                self.bound_target()?
            };
            return Ok((name, id, args));
        }
        exact_keys(args, &["handle", "method", "arguments"])?;
        let h = &args["handle"];
        let kind = field(h, "kind");
        let id = identity(h, kind, self.generation)?;
        let method = field(args, "method");
        let params = &args["arguments"];
        if kind == "element" {
            let keys: &[&str] = match method {
                "click" | "hover" => &[],
                "keys" => &["keys"],
                "select" => &["values"],
                "fill" => &["text"],
                _ => bail!("unsupported element method"),
            };
            super::options::parse(method, params, keys)?;
            return Ok((method, self.element_tab()?, params));
        }
        let (name, target, keys): (&str, &str, &[&str]) = match (kind, method) {
            ("session", "pages") if id == self.session_id() => ("tabs", "", &[]),
            ("session", "history") if id == self.session_id() => (
                "history",
                "",
                &["kind", "after_sequence", "limit", "operation_id"],
            ),
            ("session", "start_trace") if id == self.session_id() => {
                ("start_trace", "", &["name", "options"])
            }
            ("trace", "stop") => ("stop_trace", id, &[]),
            ("session", "new_page") if id == self.session_id() => ("new_page", "", &["url"]),
            ("page", "observe") => ("read", id, &["max_chars", "max_elements"]),
            ("page", "navigate") => {
                let action = params
                    .get("action")
                    .map_or(Some(""), Value::as_str)
                    .context("Invalid page navigation.")?;
                if action.is_empty() {
                    (method, id, &["url", "action"])
                } else {
                    ensure!(
                        matches!(action, "back" | "forward" | "reload" | "select")
                            && params.get("url").is_none_or(|v| v == ""),
                        "Choose a navigation action or a URL."
                    );
                    (
                        if action == "select" {
                            "select_page"
                        } else {
                            action
                        },
                        id,
                        &["url", "action"],
                    )
                }
            }
            ("page", "set_viewport") if self.approved_managed() => {
                (method, id, &["width", "height", "mode"])
            }
            ("page", "wait") if self.approved_managed() => (
                method,
                id,
                &[
                    "selector",
                    "state",
                    "timeout_ms",
                    "condition",
                    "url",
                    "backend_ref",
                ],
            ),
            ("page", "wait") => {
                ensure!(
                    params.get("selector").is_some(),
                    "A CSS selector is required."
                );
                (method, id, &["selector", "state", "timeout_ms"])
            }
            ("page", "select") => {
                ensure!(id == self.element_tab()?, "Select an element on this page.");
                (method, id, &["element", "values"])
            }
            ("page", "back" | "forward" | "reload") => (method, id, &[]),
            ("page", "mark") => (method, id, &["kind"]),
            ("page", "fill") => {
                ensure!(id == self.element_tab()?, "Select an element on this page.");
                (method, id, &["element", "text"])
            }
            ("page", "close" | "show" | "screenshot") => (method, id, &[]),
            _ => bail!("browser method unavailable in this chat"),
        };
        super::options::parse(name, params, keys)?;
        Ok((name, target, params))
    }
}
