use super::{elements::stale, field, protocol::Wire};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::{sleep, Instant};

pub const PAGE_ACTIONS: &[&str] = &["back", "forward", "reload", "select", "wait"];

pub fn wait_command(args: &Value, epoch: u64) -> Result<Value> {
    let selector = args["selector"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0'))
        .context("Invalid CSS selector.")?;
    let state = args
        .get("state")
        .map_or(Some("visible"), Value::as_str)
        .filter(|s| matches!(*s, "visible" | "hidden" | "attached" | "detached"))
        .context("Invalid browser wait condition.")?;
    let timeout = args
        .get("timeout_ms")
        .map_or(Some(5000), Value::as_u64)
        .filter(|v| *v <= 20000)
        .context("Invalid browser wait timeout.")?;
    ensure!(epoch != 0, "Invalid browser document.");
    Ok(
        json!({"action":"wait","condition":"element","state":state,"selector":selector,"timeout_ms":timeout,"document_epoch":epoch}),
    )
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

const PROBE: &str = r#"selector => {
    let element;
    try { element = document.querySelector(selector); } catch { return "invalid"; }
    if (!element) return "detached";
    const rect = element.getBoundingClientRect();
    return rect.width && rect.height && getComputedStyle(element).visibility === 'visible' ? "visible" : "hidden";
}"#;

pub(super) async fn wait(wire: &mut Wire, page: &str, cmd: &Value) -> Result<Value> {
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
    loop {
        let reply = wire
            .call(
                &frame,
                "evaluateExpression",
                json!({"expression":PROBE,
            "arg":{"value":{"s":cmd["selector"]},"handles":[]}}),
            )
            .await?;
        if wire.page(page).is_none_or(|p| p.epoch != epoch) {
            return Ok(stale());
        }
        let state = field(&reply["value"], "s");
        if !matches!(state, "visible" | "hidden" | "detached") {
            return Ok(json!({"ok":false,"phase":"wait","code":"INVALID_WAIT_SELECTOR"}));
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
