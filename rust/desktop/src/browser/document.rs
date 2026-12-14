use super::{Tab, failure, field};
use block2::RcBlock;
use eframe::egui::Context;
use objc2::{MainThreadMarker, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSError, NSString};
use objc2_web_kit::WKContentWorld;
use serde_json::{Value, json};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};
use wry::WebViewExtMacOS;

const SOURCE: &str = concat!(
    include_str!("document.js"),
    "\nreturn JSON.stringify(await interact(JSON.parse(payload)));"
);

pub(super) struct Operation {
    epoch: u64,
    previous_document: Rc<Cell<u64>>,
    output: Rc<OnceCell<Option<String>>>,
}

impl Operation {
    #[cfg(test)]
    pub(super) fn fixture(epoch: u64, result: Value) -> Self {
        Self {
            epoch,
            previous_document: Rc::new(Cell::new(epoch)),
            output: Rc::new(OnceCell::from(Some(result.to_string()))),
        }
    }

    fn start(
        view: &wry::WebView,
        request: Value,
        epoch: u64,
        previous_document: Rc<Cell<u64>>,
        ctx: &Context,
    ) -> Self {
        let output = Rc::new(OnceCell::new());
        let weak = Rc::downgrade(&output);
        let repaint = ctx.clone();
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            if let Some(output) = weak.upgrade() {
                let text = if error.is_null() {
                    unsafe { value.as_ref() }
                        .and_then(|v| v.downcast_ref::<NSString>())
                        .filter(|s| s.len() <= 5_000_000)
                        .map(|s| s.to_string())
                } else {
                    None
                };
                let _ = output.set(text);
                repaint.request_repaint();
            }
        });
        let name = NSString::from_str("payload");
        let payload = NSString::from_str(&request.to_string());
        let args = NSDictionary::<NSString, AnyObject>::from_slices::<NSString>(
            &[&name],
            &[payload.as_ref()],
        );
        let main = MainThreadMarker::new().expect("WebKit runs on the UI thread");
        unsafe {
            let world = WKContentWorld::defaultClientWorld(main);
            view.webview()
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(SOURCE),
                    Some(&args),
                    None,
                    &world,
                    Some(&done),
                );
        }
        Self {
            epoch,
            previous_document,
            output,
        }
    }
}

pub(super) fn input(action: &str) -> bool {
    matches!(action, "click" | "keys" | "fill" | "select")
}

fn refusal(code: &str) -> Value {
    let (phase, why) = match code {
        "UNSUPPORTED_BROWSER_KEY" => ("keys", "Use a single supported key or chord."),
        "STALE_ELEMENT_REFERENCE" => (
            "element",
            "Observe this tab again before using the element.",
        ),
        "ELEMENT_NOT_INTERACTABLE" => ("element", "The element is unavailable for interaction."),
        "FILL_NOT_EDITABLE" => ("element", "The selected element is not editable."),
        "INVALID_SELECT_OPTION" => ("select", "The option is unavailable or ambiguous."),
        "INVALID_BROWSER_INPUT" => ("element", "The browser input is invalid."),
        _ => return uncertain("input"),
    };
    json!({"ok":false,"code":code,"error":why,"phase":phase})
}

pub(super) fn stale() -> Value {
    refusal("STALE_ELEMENT_REFERENCE")
}

fn uncertain(action: &str) -> Value {
    match action {
        "read" | "wait" => failure("GUEST_NOT_READY", "Could not inspect this web page."),
        "fill" => failure(
            "FILL_UNCONFIRMED",
            "The edit could not be verified. Check the field before continuing.",
        ),
        _ => failure(
            "INPUT_UNCONFIRMED",
            "The input could not be verified. Inspect the page before continuing.",
        ),
    }
}

fn valid_ref(reference: &str, epoch: u64) -> bool {
    reference
        .strip_prefix(&format!("b{epoch}-"))
        .is_some_and(|n| {
            epoch > 0
                && !n.is_empty()
                && !n.starts_with('0')
                && n.bytes().all(|c| c.is_ascii_digit())
                && n.parse::<u64>().is_ok()
        })
}

fn key(chord: &str) -> Option<Value> {
    if chord.is_empty() || chord.len() > 128 || chord.chars().any(char::is_control) {
        return None;
    }
    let (modifiers, raw) = if chord == "+" {
        ("", "+")
    } else if let Some(mods) = chord.strip_suffix("++") {
        (mods, "+")
    } else {
        chord.rsplit_once('+').unwrap_or(("", chord))
    };
    if modifiers.is_empty() && raw != chord {
        return None;
    }
    let mut key = json!({});
    if !modifiers.is_empty() {
        for item in modifiers.split('+') {
            let name = match item.trim().to_ascii_lowercase().as_str() {
                "control" | "ctrl" => "ctrlKey",
                "cmd" | "command" | "meta" | "controlormeta" => "metaKey",
                "alt" | "option" => "altKey",
                "shift" => "shiftKey",
                _ => return None,
            };
            if key[name] == true {
                return None;
            }
            key[name] = true.into();
        }
    }
    let (value, code) = if raw.len() == 1 && raw.is_ascii() {
        let c = raw.as_bytes()[0] as char;
        let code = if c.is_ascii_alphabetic() {
            format!("Key{}", c.to_ascii_uppercase())
        } else if c.is_ascii_digit() {
            format!("Digit{c}")
        } else if c == ' ' {
            "Space".into()
        } else {
            String::new()
        };
        let value = if key["shiftKey"] == true {
            c.to_ascii_uppercase()
        } else {
            c
        };
        (value.to_string(), code)
    } else {
        let name = match raw.trim().to_ascii_lowercase().as_str() {
            "space" => "Space",
            "enter" | "return" => "Enter",
            "esc" | "escape" => "Escape",
            "tab" => "Tab",
            "arrowright" | "right" => "ArrowRight",
            "arrowleft" | "left" => "ArrowLeft",
            "arrowup" | "up" => "ArrowUp",
            "arrowdown" | "down" => "ArrowDown",
            "home" => "Home",
            "end" => "End",
            "pageup" => "PageUp",
            "pagedown" => "PageDown",
            "delete" => "Delete",
            "backspace" => "Backspace",
            _ => return None,
        };
        (if name == "Space" { " " } else { name }.into(), name.into())
    };
    key["key"] = value.into();
    key["code"] = code.into();
    Some(key)
}

fn valid_options(values: &Value, unique: bool) -> bool {
    let Some(options) = values
        .as_array()
        .filter(|arr| (1..=128).contains(&arr.len()))
    else {
        return false;
    };
    let mut seen = std::collections::HashSet::new();
    let mut total = 0;
    options.iter().all(|item| {
        let Some(s) = item.as_str() else { return false };
        total += s.len();
        total <= 65536 && s.len() <= 4096 && !s.contains('\0') && (!unique || seen.insert(s))
    })
}

fn wait_failure(code: &str) -> Value {
    let text = if code == "WAIT_TIMEOUT" {
        "The page condition was not met before the deadline."
    } else {
        "Invalid page wait condition."
    };
    json!({"ok":false,"phase":"wait","code":code,"error":text})
}

pub(super) fn validate(tab: &Tab, command: &Value) -> Result<(), Value> {
    let epoch = tab.document.get();
    let action = field(command, "action");
    if tab.loading.get()
        || epoch == 0
        || field(command, "tab_id") != tab.meta.id
        || command["document_epoch"] != epoch
        || (input(action) && !valid_ref(field(command, "target"), epoch))
        || field(command, "run_id").is_empty()
    {
        return Err(stale());
    }
    match action {
        "click" | "back" | "forward" | "reload" => Ok(()),
        "wait"
            if command["condition"] == "element"
                && matches!(
                    field(command, "state"),
                    "visible" | "hidden" | "attached" | "detached"
                )
                && command["timeout_ms"].as_u64().is_some_and(|n| n <= 20000)
                && command["selector"].as_str().is_some_and(|s| {
                    !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0')
                }) =>
        {
            Ok(())
        }
        "wait" => Err(wait_failure("INVALID_WAIT_SELECTOR")),
        "select" if valid_options(&command["values"], true) => Ok(()),
        "select" => Err(refusal("INVALID_SELECT_OPTION")),
        "fill"
            if command["text"]
                .as_str()
                .is_some_and(|s| s.len() <= 262144 && !s.contains('\0')) =>
        {
            Ok(())
        }
        "keys" if key(field(command, "keys")).is_some() => Ok(()),
        "keys" => Err(refusal("UNSUPPORTED_BROWSER_KEY")),
        _ => Err(refusal("INVALID_BROWSER_INPUT")),
    }
}

fn limit(command: &Value, key: &str, default: u64, max: u64) -> usize {
    command[key].as_u64().unwrap_or(default).min(max) as usize
}

fn element_limit(command: &Value) -> usize {
    limit(command, "max_elements", 1000, 1000)
}

fn observation(mut raw: Value, command: &Value, target: Value) -> Option<Value> {
    let epoch = target["document_epoch"].as_u64()?;
    let url = raw["url"].as_str()?;
    if target["url"] != url {
        return Some(failure(
            "STALE_DOCUMENT",
            "The page changed during the read.",
        ));
    }
    let title = raw["title"].as_str()?.chars().take(512).collect::<String>();
    let text = raw["text"]
        .as_str()?
        .chars()
        .take(limit(command, "max_chars", 200000, 200000))
        .collect::<String>();
    let items = raw["elements"].as_array()?;
    if items.len() > element_limit(command) {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let id = item["ref"].as_str()?;
        let mut states = ["checked", "selected"]
            .into_iter()
            .filter_map(|key| item.get(key));
        if item.as_object()?.len() != 6 + states.clone().count()
            || !states.all(Value::is_boolean)
            || !valid_ref(id, epoch)
            || !seen.insert(id)
            || !item["disabled"].is_boolean()
            || (item["disabled"] == true && !item["actions"].as_array()?.is_empty())
            || !item["actions"]
                .as_array()?
                .iter()
                .all(|a| a.as_str().is_some_and(input))
            || item["name"].as_str()?.chars().count() > 500
            || item["role"].as_str()?.len() > 320
            || item["input_type"].as_str()?.len() > 256
        {
            return None;
        }
    }
    let mut receipt = json!({"ok":true,"state":target,"title":title,"url":url,"text":text});
    receipt["elements"] = raw["elements"].take();
    Some(receipt)
}

fn navigation(op: &Operation, command: &Value, state: Value, proof: &Value) -> Option<Value> {
    let action = field(command, "action");
    let url = field(proof, "destination");
    if !matches!(action, "click" | "keys")
        || proof["dispatched"] != action
        || proof.as_object().map(|o| o.len()) != Some(2)
        || !super::permitted(url)
        || op.epoch == 0
        || command["document_epoch"] != op.epoch
        || !valid_ref(field(command, "target"), op.epoch)
        || ["tab_id", "owner_chat_id"].iter().any(|field_name| {
            field(command, field_name).is_empty() || command[field_name] != state[field_name]
        })
        || state["document_epoch"]
            .as_u64()
            .is_none_or(|epoch| epoch == 0)
        || !state["loading"].is_boolean()
    {
        return Some(uncertain(action));
    }
    if state["document_epoch"] == op.epoch {
        return None;
    }
    if op.previous_document.get() != op.epoch {
        return Some(uncertain(action));
    }
    if state["loading"] == true {
        return None;
    }
    if state["url"] != url {
        return Some(uncertain(action));
    }
    Some(
        json!({"ok":true,"state":state,"navigated":true,"input_sent":true,
        "input_receipt":{"action":action,"owner_chat_id":command["owner_chat_id"],"tab_id":command["tab_id"],
          "target":command["target"],"document_epoch":op.epoch}}),
    )
}

fn finish(op: &Operation, command: &Value, target: Value) -> Option<Value> {
    let action = field(command, "action");
    let navigable = matches!(action, "click" | "keys");
    let changed = target["document_epoch"] != op.epoch || target["loading"] != false;
    if changed && !navigable {
        return Some(if input(action) {
            uncertain(action)
        } else {
            failure("STALE_DOCUMENT", "The page changed during the read.")
        });
    }
    let Some(raw) = op
        .output
        .get()?
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    else {
        return Some(uncertain(action));
    };
    if navigable && raw.get("dispatched").is_some() {
        return navigation(op, command, target, &raw);
    }
    if changed {
        return Some(uncertain(action));
    }
    if action == "read" {
        return observation(raw, command, target).or_else(|| Some(uncertain(action)));
    }
    if action == "wait" {
        return Some(match raw.as_str() {
            Some("matched") => {
                json!({"ok":true,"state":target,"value":{"condition":"element","state":command["state"]}})
            }
            Some("timeout") => wait_failure("WAIT_TIMEOUT"),
            Some("invalid") => wait_failure("INVALID_WAIT_SELECTOR"),
            Some("stale") => stale(),
            _ => uncertain(action),
        });
    }
    if action == "select"
        && valid_options(&raw, false)
        && raw.as_array().map(Vec::len) == command["values"].as_array().map(Vec::len)
    {
        return Some(json!({"ok":true,"state":target,"value":raw}));
    }
    Some(match raw.as_str() {
        Some("invalid") if action == "select" => refusal("INVALID_SELECT_OPTION"),
        Some("applied") if input(action) && action != "select" => json!({"ok":true,"state":target}),
        Some("stale") => stale(),
        Some("unavailable") => refusal("ELEMENT_NOT_INTERACTABLE"),
        Some("readonly") if action == "fill" => refusal("FILL_NOT_EDITABLE"),
        _ => uncertain(action),
    })
}

pub(super) fn poll(
    pending: &mut Option<Operation>,
    tab: &Tab,
    command: &Value,
    target: Value,
    ctx: &Context,
) -> Option<Value> {
    if let Some(op) = pending {
        return finish(op, command, target);
    }
    let action = field(command, "action");
    let epoch = tab.document.get();
    if (input(action) || action == "wait")
        && let Err(reason) = validate(tab, command)
    {
        return Some(reason);
    }
    let Some(view) = &tab.view else {
        return Some(if input(action) || action == "wait" {
            stale()
        } else if tab.loaded.is_empty() {
            json!({"ok":true,"text":"","title":"","url":"about:blank","elements":[],"state":target})
        } else {
            failure(
                "GUEST_NOT_READY",
                "This restored address has not been loaded. Open it first.",
            )
        });
    };
    if view.url().as_deref().ok() != target["url"].as_str() {
        return Some(if input(action) {
            stale()
        } else {
            failure("STALE_DOCUMENT", "The page changed during the read.")
        });
    }
    let mut request = json!({"action":action,"epoch":epoch,"url":target["url"],
        "ref":field(command,"target"),"text":if action=="fill"{field(command,"text")}else{""},
        "keys":key(field(command,"keys")),"maxChars":limit(command,"max_chars",200000,200000),
        "maxElements":element_limit(command)});
    if action == "select" {
        request["values"] = command["values"].clone();
    } else if action == "wait" {
        for key in ["selector", "state", "timeout_ms"] {
            request[key] = command[key].clone();
        }
    }
    *pending = Some(Operation::start(
        view,
        request,
        epoch,
        tab.previous_document.clone(),
        ctx,
    ));
    None
}

#[cfg(test)]
#[path = "document_tests.rs"]
mod tests;
