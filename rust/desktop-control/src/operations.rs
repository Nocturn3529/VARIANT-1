mod input;
#[cfg(test)]
mod tests;

use crate::{driver, projection, DesktopControl};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub(super) type Birth = fn(u32) -> std::io::Result<f64>;

const INVALID: &str = "Desktop authorization could not be verified.";
const STALE: &str = "The selected desktop target changed.";

#[derive(Default)]
pub(super) struct Access {
    seen: HashSet<String>,
    live: Option<Live>,
}

#[derive(PartialEq)]
struct Scope {
    chat: String,
    run: String,
    generation: u64,
}

struct Live {
    scope: Scope,
    session: driver::Session,
    last: Option<Snapshot>,
}

struct Snapshot {
    window: Value,
    view: Value,
    at: Instant,
}

fn id(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .context(INVALID)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn failure(request: &Value, phase: &str) -> Value {
    json!({"ok":false,"operation_id":request["operation_id"],"phase":phase})
}

impl Access {
    fn reserve(&mut self, request: &Value) -> Result<Scope> {
        let op = id(&request["operation_id"])?;
        ensure!(
            op.len() == 32
                && op.bytes().all(|b| b.is_ascii_hexdigit())
                && request["schema"] == "variant1.desktop-operation.v1"
                && self.seen.len() < 65536
                && self.seen.insert(op.to_owned()),
            INVALID
        );
        let bind = &request["binding"];
        let details = &request["details"];
        ensure!(
            details["include_text"].is_boolean()
                && details["include_screenshot"].is_boolean()
                && details["input"].is_object()
                && matches!(
                    text(request, "action"),
                    "list_windows"
                        | "focus"
                        | "observe"
                        | "click"
                        | "press_key"
                        | "type_text"
                        | "set_value"
                        | "scroll"
                        | "drag"
                ),
            INVALID
        );
        Ok(Scope {
            chat: id(&bind["chat_id"])?.into(),
            run: id(&bind["run_id"])?.into(),
            generation: bind["generation"]
                .as_u64()
                .filter(|n| *n > 0)
                .context(INVALID)?,
        })
    }
}

impl DesktopControl {
    pub fn with_birth(mut self, birth: Birth) -> Self {
        self.birth = Some(birth);
        self
    }

    pub fn finish(&self, chat: &str, run: &str) {
        let mut access = self.access.lock().unwrap_or_else(|p| p.into_inner());
        if access
            .live
            .as_ref()
            .is_some_and(|s| s.scope.chat == chat && (run.is_empty() || s.scope.run == run))
        {
            access.live.take();
        }
    }

    pub fn execute(&self, request: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let Ok(mut access) = self.access.try_lock() else {
            return Ok(failure(request, "stale"));
        };
        let scope = access.reserve(request)?;
        let Some(birth) = self.birth else {
            return Ok(failure(request, "denied"));
        };
        let list = request["action"] == "list_windows";
        if self.shared.closed() || cancelled() || !cfg!(target_os = "macos") {
            return Ok(failure(request, "denied"));
        }
        if list {
            access.live.take();
            let Ok(driver) = self.config.resolve() else {
                return Ok(failure(request, "denied"));
            };
            let Ok(session) = driver::Session::open(&self.config, &driver, &self.shared, cancelled)
            else {
                return Ok(failure(request, "denied"));
            };
            access.live = Some(Live {
                scope,
                session,
                last: None,
            });
        } else if !access.live.as_ref().is_some_and(|s| s.scope == scope) {
            return Ok(failure(request, "stale"));
        }
        let live = access.live.as_mut().context(INVALID)?;
        let mut issued = false;
        let result = perform(
            request,
            birth,
            &mut live.last,
            &mut issued,
            |name, args, queued| {
                ensure!(!self.shared.closed() && !cancelled(), STALE);
                live.session
                    .call(name, args, &self.shared, cancelled, queued)
            },
        );
        match result {
            Ok(value) if !self.shared.closed() && !cancelled() => Ok(value),
            _ => {
                access.live.take();
                Ok(failure(
                    request,
                    if issued { "unknown_effect" } else { "stale" },
                ))
            }
        }
    }
}

type Call<'a> = dyn FnMut(&str, &Value, &mut bool) -> Result<Value> + 'a;

fn current(request: &Value, birth: Birth, call: &mut Call<'_>, before: bool) -> Result<Value> {
    let expected = &request["binding"]["window"];
    let details = &request["details"]["window"];
    let pid = expected["pid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 1)
        .context(INVALID)?;
    ensure!(
        pid != std::process::id()
            && birth(pid).ok() == expected["birth"].as_f64()
            && ["window_id", "hwnd", "pid", "title"]
                .iter()
                .all(|k| details[k] == expected[k])
            && details["app"] == expected["executable"],
        STALE
    );
    let raw = call("list_windows", &json!({"pid":pid}), &mut false)?;
    let mut windows = projection::windows(&raw, &birth)?
        .into_iter()
        .filter(|w| w["window_id"] == expected["window_id"]);
    let window = windows.next().context(STALE)?;
    ensure!(
        windows.next().is_none()
            && ["hwnd", "pid", "birth", "app", "executable"]
                .iter()
                .all(|k| window[k] == expected[k])
            && (!before
                || ["title", "bounds", "foreground"]
                    .iter()
                    .all(|k| window[k] == expected[k])),
        STALE
    );
    if request["action"] == "focus" && window["foreground"] == true {
        ensure!(projection::unique_foreground(&raw, &window)?, STALE);
    }
    Ok(window)
}

fn observe(window: &Value, request: &Value, call: &mut Call<'_>) -> Result<Value> {
    let details = &request["details"];
    let capture = details["include_screenshot"] == true;
    let text = details["include_text"] == true;
    let mut options = json!({"pid":window["pid"],"window_id":window["hwnd"],
        "include_screenshot":capture,"include_accessibility_tree":text,"tree_format":"elements","max_elements":400});
    if capture {
        options["max_image_dimension"] = 0.into();
    }
    let state = call("get_window_state", &options, &mut false)?;
    if request["action"] == "focus" {
        ensure!(
            ["focused", "foreground"]
                .iter()
                .all(|key| state.get(*key).is_none_or(|v| v == true)),
            STALE
        );
    }
    projection::view(window, &state, text, capture)
}

fn perform(
    request: &Value,
    birth: Birth,
    last: &mut Option<Snapshot>,
    issued: &mut bool,
    mut call: impl FnMut(&str, &Value, &mut bool) -> Result<Value>,
) -> Result<Value> {
    let previous = last.take();
    let action = text(request, "action");
    let details = &request["details"];
    let mut reply = json!({"operation_id":request["operation_id"],"ok":true});
    if action == "list_windows" {
        ensure!(
            details["include_text"] == false
                && details["include_screenshot"] == false
                && details["window"].is_null()
                && details["target"].is_null()
                && details["view_id"].is_null(),
            INVALID
        );
        let raw = call("list_windows", &json!({}), &mut false)?;
        let mut windows = projection::windows(&raw, &birth)?;
        windows.retain(|w| w["pid"] != std::process::id());
        reply["windows"] = Value::Array(windows);
        return Ok(reply);
    }
    let mut window = current(request, birth, &mut call, true)?;
    if action == "focus" {
        // We can confirm existing focus, never silently switch applications.
        if window["foreground"] != true {
            return Ok(failure(request, "denied"));
        }
        ensure!(
            details["include_screenshot"] == false
                && details["include_text"] == true
                && details["target"].is_null()
                && details["view_id"].is_null()
                && details["input"]
                    .as_object()
                    .is_some_and(|input| input.is_empty()),
            INVALID
        );
    } else if action != "observe" {
        let snapshot = previous.context(STALE)?;
        ensure!(
            snapshot.window == window && snapshot.at.elapsed() <= Duration::from_secs(300),
            STALE
        );
        let (method, args) = input::prepare(request, &snapshot.view)?;
        let receipt = call(method, &args, issued)?;
        ensure!(*issued, STALE);
        if matches!(text(&receipt, "effect"), "refused" | "none") {
            ensure!(
                receipt.get("input_sent").is_none_or(|v| v == false)
                    && receipt.get("ok").is_none_or(|v| v == false),
                STALE
            );
            *issued = false;
            return Ok(failure(request, "denied"));
        }
        ensure!(
            receipt.get("ok").is_none_or(|v| v == true)
                && receipt.get("input_sent").is_none_or(|v| v == true)
                && receipt.get("effect").is_none_or(|v| v == "confirmed")
                && (receipt["effect"] == "confirmed" || receipt["input_sent"] == true)
                && ["pid", "window_id"]
                    .iter()
                    .all(|k| receipt.get(k).is_none_or(|v| v == &args[k]))
                && receipt["delivery_mode"] != "foreground"
                && receipt["delivery"]["mode"] != "foreground",
            STALE
        );
        reply["input_sent"] = true.into();
        window = current(request, birth, &mut call, false)?;
    }
    let mut view = observe(&window, request, &mut call)?;
    ensure!(window == current(request, birth, &mut call, false)?, STALE);
    if let Some(data) = view.as_object_mut().context(STALE)?.remove("data_b64") {
        ensure!(details["include_screenshot"] == true, STALE);
        reply["data_b64"] = data;
    }
    let mut bound = view.clone();
    for k in ["include_text", "include_screenshot"] {
        bound[k] = details[k].clone();
    }
    *last = Some(Snapshot {
        window: window.clone(),
        view: bound,
        at: Instant::now(),
    });
    reply["window"] = window;
    reply["view"] = view;
    Ok(reply)
}
