use super::{
    elements::{stale, Observation},
    field,
    protocol::Wire,
    settings,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};

pub const PAGE_ACTIONS: &[&str] = &["back", "forward", "reload", "select", "wait"];

pub fn viewport(args: &Value) -> Result<Value> {
    const INVALID: &str =
        "Use width 320–3840 and height 240–2160 in CSS pixels, or mode='auto' with no dimensions.";
    let mode = args.get("mode").map_or(Some("fixed"), Value::as_str);
    if mode == Some("auto") {
        ensure!(args["width"].is_null() && args["height"].is_null(), INVALID);
        return Ok(json!({"mode":"auto","width":1280,"height":800}));
    }
    ensure!(
        matches!(mode, Some("fixed" | "explicit"))
            && args["width"]
                .as_u64()
                .is_some_and(|n| (320..=3840).contains(&n))
            && args["height"]
                .as_u64()
                .is_some_and(|n| (240..=2160).contains(&n)),
        INVALID
    );
    Ok(json!({"mode":"fixed","width":args["width"],"height":args["height"]}))
}

fn positive(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

pub fn reference_epoch(reference: &str) -> Option<u64> {
    let (epoch, node) = reference.strip_prefix('b')?.split_once('-')?;
    positive(node)?;
    positive(epoch)
}

pub fn wait_command(args: &Value, epoch: u64) -> Result<Value> {
    wait_options(args, epoch, "url")
}

pub(super) fn validate_wait(command: &Value) -> Result<()> {
    let epoch = command["document_epoch"].as_u64().unwrap_or_default();
    ensure!(
        wait_options(command, epoch, "expected_url")?
            .as_object()
            .is_some_and(|fields| fields.iter().all(|(k, v)| command[k] == *v)),
        "Invalid browser wait."
    );
    Ok(())
}

fn wait_options(args: &Value, epoch: u64, url_key: &str) -> Result<Value> {
    const INVALID: &str = "Invalid browser wait condition.";
    ensure!(args.is_object() && epoch != 0, INVALID);
    let selector = args.get("selector");
    let state = args.get("state");
    let reference = args.get("backend_ref");
    let url = args.get(url_key);
    let condition = match args.get("condition") {
        Some(value) => value.as_str().context(INVALID)?,
        None if selector.is_some() || reference.is_some() => "element",
        None => "timeout",
    };
    ensure!(
        reference.is_none() || condition == "element" && selector.is_none(),
        INVALID
    );
    let timeout = args
        .get("timeout_ms")
        .map_or(Some(5000), Value::as_u64)
        .filter(|v| *v <= 20000)
        .context("Invalid browser wait timeout.")?;
    let mut command =
        json!({"action":"wait","condition":condition,"timeout_ms":timeout,"document_epoch":epoch});
    match condition {
        "element" if url.is_none() => {
            if let Some(reference) = reference {
                ensure!(
                    reference
                        .as_str()
                        .is_some_and(|id| id.len() <= 42 && reference_epoch(id) == Some(epoch)),
                    "Invalid or stale browser reference. Observe the tab again."
                );
                command["backend_ref"] = reference.clone();
            } else {
                command["selector"] = selector
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0'))
                    .context("Invalid CSS selector.")?
                    .into();
            }
            command["state"] = state
                .map_or(Some("visible"), Value::as_str)
                .filter(|s| matches!(*s, "visible" | "hidden" | "attached" | "detached"))
                .context(INVALID)?
                .into();
        }
        "load_state" if selector.is_none() && url.is_none() => {
            command["state"] = state
                .map_or(Some("domcontentloaded"), Value::as_str)
                .filter(|s| super::protocol::LOAD_STATES.contains(s))
                .context(INVALID)?
                .into();
        }
        "url" if selector.is_none() && state.is_none() => {
            let expected = url
                .and_then(Value::as_str)
                .filter(|s| s.len() <= 4000)
                .context(INVALID)?;
            settings::navigation(expected)?;
            command["expected_url"] = expected.into();
        }
        "timeout" if selector.is_none() && state.is_none() && url.is_none() => {}
        _ => anyhow::bail!(INVALID),
    }
    Ok(command)
}

pub fn selection_values(args: &Value) -> Result<Value> {
    let values = if args.is_string() {
        std::slice::from_ref(args)
    } else {
        args.as_array()
            .context("Select requires a value or list of values.")?
            .as_slice()
    };
    ensure!(
        (1..=128).contains(&values.len())
            && values.iter().all(|v| v
                .as_str()
                .is_some_and(|s| s.len() <= 4096 && !s.contains('\0')))
            && values
                .iter()
                .map(|v| v.as_str().unwrap().len())
                .sum::<usize>()
                <= 65536,
        "Invalid browser option values."
    );
    Ok(Value::Array(values.to_owned()))
}

const PROBE: &str = r#"(candidate, selector) => {
    let element = candidate;
    if (selector !== null) {
        try { element = document.querySelector(selector); } catch { return "invalid"; }
    }
    if (element && element.ownerDocument !== document) return "invalid";
    if (!element || !element.isConnected) return "detached";
    const rect = element.getBoundingClientRect();
    return rect.width && rect.height && getComputedStyle(element).visibility === 'visible' ? "visible" : "hidden";
}"#;

pub(super) async fn wait(
    wire: &mut Wire,
    page: &str,
    observed: &Observation,
    cmd: &Value,
) -> Result<Value> {
    let current = wire.page(page).context("Missing page.")?;
    let epoch = current.epoch;
    let frame = current.frame.clone();
    let wanted = field(cmd, "state");
    let deadline = Instant::now()
        + Duration::from_millis(
            cmd["timeout_ms"]
                .as_u64()
                .context("Missing wait timeout.")?,
        );
    if cmd["condition"] != "element" {
        return wait_for_frame(wire, page, &frame, cmd, deadline).await;
    }
    let (receiver, probe) = if let Some(reference) = cmd["backend_ref"].as_str() {
        let Some(handle) = observed.handle(wire, page, epoch, reference) else {
            return Ok(stale());
        };
        (
            handle,
            json!({"expression":format!("el => ({PROBE})(el, null)"),
            "arg":{"value":{"v":"null"},"handles":[]}}),
        )
    } else {
        (
            frame.as_str(),
            json!({"expression":format!("selector => ({PROBE})(null, selector)"),
            "arg":{"value":{"s":cmd["selector"]},"handles":[]}}),
        )
    };
    loop {
        let reply = wire
            .call(receiver, "evaluateExpression", probe.clone())
            .await?;
        if wire.page(page).is_none_or(|p| p.epoch != epoch) {
            return Ok(stale());
        }
        let state = field(&reply["value"], "s");
        if !matches!(state, "visible" | "hidden" | "detached") {
            return Ok(if cmd.get("backend_ref").is_some() {
                stale()
            } else {
                json!({"ok":false,"phase":"wait","code":"INVALID_WAIT_SELECTOR"})
            });
        }
        if state == wanted
            || wanted == "attached" && state != "detached"
            || wanted == "hidden" && state == "detached"
        {
            return Ok(json!({"value":{"state":wanted,"condition":"element"}}));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(json!({"ok":false,"phase":"wait","code":"WAIT_TIMEOUT"}));
        }
        sleep(remaining.min(Duration::from_millis(60))).await;
    }
}

async fn wait_for_frame(
    wire: &mut Wire,
    page: &str,
    frame: &str,
    cmd: &Value,
    deadline: Instant,
) -> Result<Value> {
    let condition = field(cmd, "condition");
    let mut initial = true;
    loop {
        let Some(current) = wire.managed_frame(page, frame) else {
            return Ok(stale());
        };
        if condition != "url" && cmd["document_epoch"] != current.epoch {
            return Ok(stale());
        }
        let expired = Instant::now() >= deadline;
        if initial || !expired {
            if condition == "url" && cmd["expected_url"] == current.url && current.loaded("load") {
                return Ok(json!({"value":{"condition":"url","url":current.url}}));
            }
            if condition == "load_state" && current.loaded(field(cmd, "state")) {
                return Ok(json!({"value":{"condition":"load_state","state":cmd["state"]}}));
            }
        }
        if expired {
            return Ok(if condition == "timeout" {
                json!({"value":{"condition":"timeout","elapsed_ms":cmd["timeout_ms"]}})
            } else {
                json!({"ok":false,"phase":"wait","code":"WAIT_TIMEOUT"})
            });
        }
        initial = false;
        if let Ok(message) = timeout_at(deadline, wire.driver.recv()).await {
            wire.event(message?).await?;
        }
    }
}

pub(super) async fn navigate(
    wire: &mut Wire,
    page: &str,
    cmd: &Value,
    timeout: u64,
) -> Result<Value> {
    let epoch = wire.page(page).context("Missing browser tab.")?.epoch;
    if cmd["document_epoch"] != epoch {
        return Ok(stale());
    }
    let action = field(cmd, "action");
    let method = match action {
        "back" => "goBack",
        "forward" => "goForward",
        "reload" => "reload",
        _ => anyhow::bail!("Unsupported browser navigation."),
    };
    let result = wire
        .call(
            page,
            method,
            json!({"waitUntil":"domcontentloaded","timeout":timeout}),
        )
        .await?;
    let current = wire.page(page).context("Missing browser tab.")?;
    Ok(
        json!({"navigated":action=="reload" || current.epoch!=epoch || result["response"].is_object()}),
    )
}

const OPTIONS: &str = r#"(el,values) => {
    if (!el.isConnected || el.ownerDocument !== document || el.localName !== 'select' || el.matches(':disabled')
        || el.getAttribute('aria-disabled') === 'true' || !el.getClientRects().length) return "";
    const requested = JSON.parse(values);
    if (!el.multiple && requested.length > 1) return "";
    const options = Array.from(el.options);
    const chosen = requested.map(v => options.find(option => option.value === v) || options.find(option => option.label === v));
    if (new Set(chosen).size !== requested.length || chosen.some(opt => !opt || opt.matches(':disabled'))) return "";
    return JSON.stringify(chosen.map(opt => [opt.index,opt.value,opt.label]));
}"#;

pub(super) async fn select(
    wire: &mut Wire,
    page: &str,
    handle: &str,
    cmd: &Value,
    timeout: u64,
) -> Result<Value> {
    let values = selection_values(&cmd["values"])?;
    let args = serde_json::to_string(&values)?;
    let preflight = wire
        .call(
            handle,
            "evaluateExpression",
            json!({"expression":OPTIONS,"arg":{"value":{"s":args},"handles":[]}}),
        )
        .await?;
    if wire
        .page(page)
        .is_none_or(|p| cmd["document_epoch"] != p.epoch)
        || !wire.element(handle)
    {
        return Ok(stale());
    }
    let text = field(&preflight["value"], "s");
    if text.is_empty() {
        return Ok(
            json!({"ok":false,"phase":"select","code":"INVALID_SELECT_OPTION","input_sent":false}),
        );
    }
    ensure!(text.len() <= 262144, "Invalid option list.");
    let chosen: Vec<(u32, String, String)> = serde_json::from_str(text)?;
    ensure!(
        values.as_array().is_some_and(|v| v.len() == chosen.len())
            && chosen
                .iter()
                .zip(values.as_array().unwrap())
                .all(|((_, value, label), wanted)| wanted == value || wanted == label),
        "Invalid options."
    );
    let options: Vec<_> = chosen
        .iter()
        .map(|(index, value, label)| json!({"index":index,"value":value,"label":label}))
        .collect();
    let result = wire
        .call(
            handle,
            "selectOption",
            json!({"elements":[],"options":options,"timeout":timeout}),
        )
        .await?;
    ensure!(
        result["values"].is_array(),
        "Missing browser option receipt."
    );
    let selected = selection_values(&result["values"])?;
    let mut expected = chosen;
    expected.sort_by_key(|c| c.0);
    let expected: Vec<_> = expected.into_iter().map(|(_, value, _)| value).collect();
    ensure!(
        selected == json!(expected),
        "Browser selection was not confirmed."
    );
    Ok(json!({"value":selected}))
}
