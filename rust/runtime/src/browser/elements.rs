use super::{
    field,
    protocol::{guid, Wire},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;

const NODES: &str = r#"() => {
    const nodes = document.querySelectorAll('a[href], button, input:not([type=hidden]), textarea, select, [role], [contenteditable=true], [tabindex]');
    const visible = [];
    for (const node of nodes) {
        const style = getComputedStyle(node);
        if (node.getClientRects().length && style.visibility === 'visible' && !node.closest('[inert]')) visible.push(node);
        if (visible.length === NODE_LIMIT) break;
    }
    return visible;
}"#;

const OBSERVE: &str = r#"nodes => JSON.stringify({
    text: (document.body?.innerText || '').slice(0,400000),
    elements: nodes.map(node => {
        const kind = node.localName;
        const input_type = kind === 'input' ? node.type : '';
        const role = node.getAttribute('role') || ({a:'link', button:'button', input:({checkbox:'checkbox',radio:'radio',button:'button',submit:'button',range:'slider'})[input_type]||'textbox',textarea:'textbox', select:'combobox'})[kind] || kind;
        const name = node.getAttribute('aria-label') || node.labels?.[0]?.innerText || node.placeholder || node.getAttribute('title') || node.innerText || node.getAttribute('name') || '';
        const disabled = node.matches(':disabled') || node.getAttribute('aria-disabled') === 'true' || !node.isConnected || input_type==='file';
        const editable = !node.readOnly && (kind==='textarea' || node.isContentEditable || ['text','email','number','password','search','tel','url','date','time','month','week','datetime-local','color','range'].includes(input_type));
        return {name:String(name).slice(0,256), role:String(role).slice(0,64), input_type, disabled, editable, selectable:kind === "select"};
    })
})"#;

fn expression(code: &str) -> Value {
    json!({"expression":code,"arg":{"value":{"v":"null"},"handles":[]}})
}

struct Element {
    handle: String,
    editable: bool,
    selectable: bool,
    disabled: bool,
}

#[derive(Default)]
pub(super) struct Observation {
    epoch: u64,
    counter: u64,
    targets: HashMap<String, Element>,
    pub login: bool,
}

pub(super) fn stale() -> Value {
    refusal("STALE_ELEMENT_REFERENCE")
}

fn refusal(code: &str) -> Value {
    json!({"ok":false,"phase":"element","code":code,"error":"Observe the target before continuing."})
}

fn supported_chord(keys: &str) -> bool {
    if keys.is_empty() || keys.len() > 128 || keys.chars().any(char::is_control) {
        return false;
    }
    let mut parts = keys.split('+');
    let Some(key) = parts.next_back() else {
        return false;
    };
    let mut seen = std::collections::HashSet::new();
    if !parts.all(|value| {
        matches!(
            value,
            "Alt" | "Meta" | "Control" | "Shift" | "ControlOrMeta"
        ) && seen.insert(value)
    }) {
        return false;
    }
    key.len() == 1 && key.as_bytes()[0].is_ascii_graphic()
        || matches!(
            key,
            "Enter"
                | "Escape"
                | "Backspace"
                | "Tab"
                | "Delete"
                | "Space"
                | "ArrowRight"
                | "ArrowLeft"
                | "ArrowUp"
                | "ArrowDown"
                | "End"
                | "Home"
                | "PageUp"
                | "PageDown"
                | "Insert"
        )
}

impl Observation {
    pub fn count(&self) -> usize {
        self.targets.len()
    }
    pub async fn clear(&mut self, wire: &mut Wire) -> Result<()> {
        self.login = false;
        self.epoch = 0;
        for (_, target) in self.targets.drain() {
            if wire.element(&target.handle) {
                wire.dispatch(&target.handle, "dispose", json!({})).await?;
            }
        }
        Ok(())
    }

    pub async fn read(
        &mut self,
        wire: &mut Wire,
        page: &str,
        max: usize,
        limit: usize,
    ) -> Result<Value> {
        self.clear(wire).await?;
        let current = wire.page(page).context("Missing page.")?;
        let frame = current.frame.clone();
        let epoch = current.epoch;
        let query = if limit == 0 {
            "() => []".to_owned()
        } else {
            NODES.replace("NODE_LIMIT", &limit.min(256).to_string())
        };
        let array = wire
            .call(&frame, "evaluateExpressionHandle", expression(&query))
            .await?;
        let nodes = guid(&array["handle"])?;
        let snapshot = wire
            .call(&nodes, "evaluateExpression", expression(OBSERVE))
            .await?;
        let view: Value = serde_json::from_str(
            snapshot["value"]["s"]
                .as_str()
                .context("Missing page text.")?,
        )?;
        let content = view["text"].as_str().context("Invalid page text.")?;
        let rows = view["elements"].as_array().context("Invalid elements.")?;
        ensure!(rows.len() <= limit.min(256), "Too many browser elements.");
        let values = wire.call(&nodes, "getPropertyList", json!({})).await?;
        wire.call(&nodes, "dispose", json!({})).await?;
        let properties = values["properties"]
            .as_array()
            .context("Missing browser targets.")?;
        ensure!(
            properties.len() == rows.len() && wire.page(page).is_some_and(|p| p.epoch == epoch),
            "Document changed."
        );
        let mut elements = Vec::with_capacity(rows.len());
        self.epoch = epoch;
        for (index, (target, row)) in properties.iter().zip(rows).enumerate() {
            let name = field(row, "name");
            let role = field(row, "role");
            let input_type = field(row, "input_type");
            let handle = guid(&target["value"])?;
            ensure!(
                field(target, "name") == index.to_string()
                    && wire.element(&handle)
                    && name.len() <= 1024
                    && role.len() <= 256
                    && input_type.len() <= 64,
                "Invalid browser target."
            );
            let disabled = row["disabled"] != false;
            let editable = row["editable"] == true;
            let selectable = row["selectable"] == true;
            self.login |= input_type == "password";
            let actions = if disabled {
                json!([])
            } else if selectable {
                json!(["click", "keys", "select"])
            } else if editable {
                json!(["click", "fill", "keys"])
            } else {
                json!(["click", "keys"])
            };
            self.counter = self
                .counter
                .checked_add(1)
                .context("Browser observation limit reached.")?;
            let reference = format!("b{epoch}-{}", self.counter);
            elements.push(
                json!({"ref":reference,"name":name,"role":role,"input_type":input_type,
                "disabled":disabled,"actions":actions}),
            );
            self.targets.insert(
                reference,
                Element {
                    handle,
                    editable,
                    selectable,
                    disabled,
                },
            );
        }
        Ok(json!({"text":content.chars().take(max).collect::<String>(),"elements":elements}))
    }

    pub async fn input(
        &self,
        wire: &mut Wire,
        page: &str,
        command: &Value,
        timeout: u64,
    ) -> Result<Value> {
        let Some(target) = self.targets.get(field(command, "target")) else {
            return Ok(stale());
        };
        if command["document_epoch"] != self.epoch
            || wire.page(page).is_none_or(|p| p.epoch != self.epoch)
            || !wire.element(&target.handle)
        {
            return Ok(stale());
        }
        if target.disabled {
            return Ok(refusal("ELEMENT_NOT_INTERACTABLE"));
        }
        let (method, params) = match field(command, "action") {
            "fill" => {
                if !target.editable {
                    return Ok(refusal("FILL_NOT_EDITABLE"));
                }
                let Some(text) = command["text"]
                    .as_str()
                    .filter(|s| s.len() <= 262144 && !s.contains('\0'))
                else {
                    return Ok(refusal("INVALID_BROWSER_INPUT"));
                };
                ("fill", json!({"value":text,"timeout":timeout}))
            }
            "select" => {
                if !target.selectable {
                    return Ok(refusal("ELEMENT_NOT_INTERACTABLE"));
                }
                return super::controls::select(wire, page, &target.handle, command, timeout).await;
            }
            "keys" => {
                let chord = field(command, "keys");
                if !supported_chord(chord) {
                    return Ok(
                        json!({"ok":false,"phase":"keys","code":"UNSUPPORTED_BROWSER_KEY",
                    "error":"Use a single browser key or chord."}),
                    );
                }
                ("press", json!({"key":chord,"timeout":timeout}))
            }
            "click" => ("click", json!({"timeout":timeout})),
            _ => return Ok(refusal("INVALID_BROWSER_INPUT")),
        };
        let attached=wire.call(&target.handle,"evaluateExpression",expression(
            "el => el.isConnected && el.ownerDocument === document && el.getClientRects().length > 0"
        )).await?;
        if attached["value"]["b"] != true || wire.page(page).is_none_or(|p| p.epoch != self.epoch) {
            return Ok(stale());
        }
        wire.call(&target.handle, method, params).await?;
        Ok(json!({}))
    }
}

pub(super) async fn capture(wire: &mut Wire, page: &str, timeout: u64) -> Result<Value> {
    let epoch = wire.page(page).context("Missing page.")?.epoch;
    let mut shot = wire
        .call(page, "screenshot", json!({"type":"png","timeout":timeout}))
        .await?;
    let body = shot["binary"].take();
    let data = body
        .as_str()
        .filter(|s| s.len() <= 8_000_000)
        .context("Invalid screenshot.")?;
    ensure!(
        wire.page(page).is_some_and(|p| p.epoch == epoch),
        "Document changed during capture."
    );
    let raw = STANDARD.decode(data)?;
    let image = image::ImageReader::with_format(std::io::Cursor::new(raw), image::ImageFormat::Png);
    let (w, h) = image.into_dimensions()?;
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 16_777_216,
        "Invalid screenshot size."
    );
    Ok(json!({"media_type":"image/png","image_width":w,"image_height":h,"data_b64":body}))
}
