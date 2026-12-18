use super::{
    field,
    protocol::{guid, Wire},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const NODES: &str = r#"() => {
    const selector = 'a[href],button,input,textarea,select,summary,[contenteditable=true],[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=textbox],[role=combobox],[role=option],[tabindex]';
    const nodes = document.createTreeWalker(document, NodeFilter.SHOW_ELEMENT);
    const visible = [];
    for (let node = nodes.nextNode(); node && visible.length < NODE_LIMIT; node = nodes.nextNode()) {
        if (!node.matches(selector) || node.closest('[inert]')) continue;
        const style = getComputedStyle(node);
        if (style.visibility !== 'visible' || style.display === 'none' || Number(style.opacity) <= 0) continue;
        const box = node.getBoundingClientRect();
        if (box.width > 0 && box.height > 0) visible.push(node);
    }
    return visible;
}"#;

const OBSERVE: &str = r#"nodes => ({
    text: (document.body?.innerText || '').slice(0,400000),
    elements: nodes.map(node => {
        const kind = node.localName;
        const input_type = kind === 'input' ? node.type : '';
        const role = node.getAttribute('role') || ({a:'link', button:'button', summary:'button', input:({checkbox:'checkbox',radio:'radio',button:'button',submit:'button',reset:'button',range:'slider'})[input_type]||'textbox',textarea:'textbox', select:'combobox'})[kind] || kind;
        const name = node.getAttribute('aria-label') || node.labels?.[0]?.innerText || node.placeholder || node.getAttribute('title') || node.innerText || node.getAttribute('name') || '';
        const disabled = node.matches(':disabled') || node.getAttribute('aria-disabled') === 'true' || !node.isConnected || input_type==='file';
        const editable = !node.readOnly && (kind==='textarea' || node.isContentEditable || ['text','email','number','password','search','tel','url','date','time','month','week','datetime-local','color','range'].includes(input_type));
        const aria = key => {
            const flag = node.getAttribute(key);
            return flag === 'true' ? true : flag === 'false' ? false : null;
        };
        const checked = ['radio','checkbox'].includes(input_type) ? !!node.checked : aria('aria-checked');
        const selected = kind === 'option' ? !!node.selected : aria('aria-selected');
        return {name:String(name).slice(0,256), role:String(role).slice(0,64), input_type, disabled, editable, checked, selected, selectable:kind === "select"};
    })
})"#;

const STRUCTURE: &str = r#"text => {
    const tags = new Set('main section article aside header footer nav div span p blockquote pre code strong em b i small mark sub sup h1 h2 h3 h4 h5 h6 ol ul li dl dt dd figure figcaption table caption thead tbody tfoot tr td th a'.split(' '));
    const roles = new Set('main heading region navigation banner contentinfo complementary article list listitem table row columnheader rowheader cell group link button tab tabpanel tablist alert status note figure'.split(' '));
    const events = [];
    let cursor = 0, visited = 0, scanned = 0, limit = false;
    const span = n => Number.isInteger(n) && n >= 1 && n <= 100 ? n : 1;
    const visit = (node, depth) => {
        if (++visited > 65536 || depth > 64 || events.length >= 32768) {
            limit = true;
            return;
        }
        if (node.nodeType === Node.TEXT_NODE) {
            if (cursor >= text.length) return;
            scanned += node.length;
            if (scanned > 1048576) {
                limit = true;
                return;
            }
            const words = node.data.replace(/\s+/g,' ').trim().slice(0,text.length-cursor);
            if (!words) return;
            const offset = text.slice(cursor, cursor+words.length+256).indexOf(words);
            if (offset < 0) return;
            cursor += offset;
            events.push([cursor, cursor+words.length]);
            cursor += words.length;
            return;
        }
        if (node.nodeType !== Node.ELEMENT_NODE || node.namespaceURI !== 'http://www.w3.org/1999/xhtml') return;
        if (node.matches('script,style,template,noscript,iframe,object,embed,canvas,video,audio,form,input,textarea,option,select,[hidden],[inert],[aria-hidden=true]') || node.isContentEditable) return;
        const style = getComputedStyle(node);
        if (style.visibility !== 'visible' || style.display === 'none' || style.contentVisibility === 'hidden' || Number(style.opacity) <= 0) return;
        const box = node.getBoundingClientRect();
        if (style.display !== 'contents' && !(box.width > 0 && box.height > 0)) return;
        const tag = node.localName;
        const keep = tags.has(tag);
        if (keep) {
            const role = node.getAttribute('role');
            const cell = tag === 'td' || tag === 'th';
            events.push([tag, roles.has(role) ? role : '', cell ? span(node.colSpan) : 1, cell ? span(node.rowSpan) : 1]);
        }
        for (let child=node.firstChild; child && !limit; child=child.nextSibling) visit(child, depth+1);
        if (keep && !limit) events.push(null);
    };
    if (document.body) visit(document.body, 0);
    return limit || events.length > 32768 ? 'limit' : events;
}"#;

fn expression(code: &str) -> Value {
    json!({"expression":code,"arg":{"value":{"v":"null"},"handles":[]}})
}

fn observation(max: usize, include_html: bool) -> Value {
    if !include_html {
        return expression(&format!("nodes => JSON.stringify(({OBSERVE})(nodes))"));
    }
    expression(&format!(
        r#"nodes => {{
            const view = ({OBSERVE})(nodes);
            view.text = [...view.text.toWellFormed()].slice(0,{max}).join('');
            view.html_structure = ({STRUCTURE})(view.text);
            return JSON.stringify(view);
        }}"#
    ))
}

fn node_query(limit: usize) -> Result<String> {
    ensure!(limit <= 1000, "Invalid element limit.");
    Ok(if limit == 0 {
        "() => []".to_owned()
    } else {
        NODES.replace("NODE_LIMIT", &limit.to_string())
    })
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
        self.expire(wire).await
    }

    pub(super) async fn expire(&mut self, wire: &mut Wire) -> Result<()> {
        self.epoch = 0;
        for target in std::mem::take(&mut self.targets).into_values() {
            wire.dispose_element(&target.handle).await?;
        }
        Ok(())
    }

    pub async fn read(
        &mut self,
        wire: &mut Wire,
        page: &str,
        max: usize,
        limit: usize,
        include_html: bool,
        managed: bool,
    ) -> Result<Value> {
        let query = node_query(limit)?;
        self.clear(wire).await?;
        let current = wire.page(page).context("Missing page.")?;
        let frame = current.frame.clone();
        let epoch = current.epoch;
        let array = wire
            .call(&frame, "evaluateExpressionHandle", expression(&query))
            .await?;
        let nodes = guid(&array["handle"])?;
        let snapshot = wire
            .call(&nodes, "evaluateExpression", observation(max, include_html))
            .await?;
        let mut view: Value = serde_json::from_str(
            snapshot["value"]["s"]
                .as_str()
                .filter(|s| s.len() <= 8 * 1024 * 1024)
                .context("Missing page text.")?,
        )
        .ok()
        .context("Invalid page observation.")?;
        let content = view["text"].as_str().context("Invalid page text.")?;
        let rows = view["elements"].as_array().context("Invalid elements.")?;
        ensure!(rows.len() <= limit, "Too many browser elements.");
        let values = wire.call(&nodes, "getPropertyList", json!({})).await?;
        wire.call(&nodes, "dispose", json!({})).await?;
        let properties = values["properties"]
            .as_array()
            .context("Missing browser targets.")?;
        ensure!(
            wire.page(page).is_some_and(|p| p.epoch == epoch),
            "Document changed."
        );
        let elements = self.bind(epoch, properties, rows, managed, |handle| {
            wire.element(handle)
        })?;
        let mut result =
            json!({"text":content.chars().take(max).collect::<String>(),"elements":elements});
        if include_html {
            result["html_structure"] = view["html_structure"].take();
        }
        Ok(result)
    }

    fn bind(
        &mut self,
        epoch: u64,
        properties: &[Value],
        rows: &[Value],
        managed: bool,
        live: impl Fn(&str) -> bool,
    ) -> Result<Vec<Value>> {
        ensure!(properties.len() == rows.len(), "Invalid browser targets.");
        let mut elements = Vec::with_capacity(rows.len());
        let mut handles = HashSet::with_capacity(rows.len());
        let mut next = Self {
            epoch,
            counter: self.counter,
            targets: HashMap::with_capacity(rows.len()),
            login: false,
        };
        for (index, (target, row)) in properties.iter().zip(rows).enumerate() {
            let name = field(row, "name");
            let role = field(row, "role");
            let input_type = field(row, "input_type");
            let handle = guid(&target["value"])?;
            ensure!(
                field(target, "name") == index.to_string()
                    && live(&handle)
                    && handles.insert(field(&target["value"], "guid"))
                    && name.len() <= 1024
                    && role.len() <= 256
                    && input_type.len() <= 64,
                "Invalid browser target."
            );
            let disabled = row["disabled"] != false;
            let editable = row["editable"] == true;
            let selectable = row["selectable"] == true;
            next.login |= input_type == "password";
            let mut actions = if disabled {
                Vec::new()
            } else if selectable {
                vec!["click", "keys", "select"]
            } else if editable {
                vec!["click", "fill", "keys"]
            } else {
                vec!["click", "keys"]
            };
            if !disabled && managed {
                actions.push("hover");
            }
            next.counter = next
                .counter
                .checked_add(1)
                .context("Browser observation limit reached.")?;
            let reference = format!("b{epoch}-{}", next.counter);
            let mut public = json!({"ref":reference,"name":name,"role":role,"input_type":input_type,
                "disabled":disabled,"actions":actions});
            for flag in ["checked", "selected"] {
                if let Some(value) = row[flag].as_bool() {
                    public[flag] = value.into();
                }
            }
            elements.push(public);
            next.targets.insert(
                reference,
                Element {
                    handle,
                    editable,
                    selectable,
                    disabled,
                },
            );
        }
        *self = next;
        Ok(elements)
    }

    fn target(&self, wire: &Wire, page: &str, epoch: u64, reference: &str) -> Option<&Element> {
        let element = self.targets.get(reference)?;
        (epoch == self.epoch
            && wire.page(page).is_some_and(|p| p.epoch == epoch)
            && wire.element(&element.handle))
        .then_some(element)
    }

    pub(super) fn handle(
        &self,
        wire: &Wire,
        page: &str,
        epoch: u64,
        reference: &str,
    ) -> Option<&str> {
        self.target(wire, page, epoch, reference)
            .map(|element| element.handle.as_str())
    }

    pub async fn input(
        &mut self,
        wire: &mut Wire,
        page: &str,
        command: &Value,
        timeout: u64,
    ) -> Result<Value> {
        let Some(target) = self.target(
            wire,
            page,
            command["document_epoch"].as_u64().unwrap_or_default(),
            field(command, "target"),
        ) else {
            return Ok(stale());
        };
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
            "hover" => ("hover", json!({"timeout":timeout})),
            _ => return Ok(refusal("INVALID_BROWSER_INPUT")),
        };
        let attached=wire.call(&target.handle,"evaluateExpression",expression(
            "el => el.isConnected && el.ownerDocument === document && el.getClientRects().length > 0"
        )).await?;
        if attached["value"]["b"] != true || wire.page(page).is_none_or(|p| p.epoch != self.epoch) {
            return Ok(stale());
        }
        if !wire
            .input_confirmed(page, self.epoch, &target.handle, method, params)
            .await?
        {
            self.expire(wire).await?;
            return Ok(json!({"ok":false,"phase":"action","code":"UNCONFIRMED",
                "error":"Browser input timed out. Observe the page before continuing."}));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn properties(size: usize) -> Vec<Value> {
        (0..size)
            .map(|index| json!({"name":index.to_string(), "value":{"guid":format!("h{index}")}}))
            .collect()
    }

    #[test]
    fn explicit_element_limits_keep_all_requested_handles_and_revoke_prior_ones() -> Result<()> {
        let mut view = Observation::default();
        let mut last = String::new();
        for size in [1, 256, 257, 999, 1000, 1000, 0] {
            let query = node_query(size)?;
            if size == 0 {
                assert_eq!(query, "() => []");
            } else {
                assert!(query.contains(&format!("visible.length < {size}")));
            }
            let rows = vec![json!({"disabled":false,"role":"button"}); size];
            let result = view.bind(71, &properties(size), &rows, false, |_| true)?;
            assert_eq!(result.len(), size);
            assert_eq!(view.count(), size);
            assert!(!view.targets.contains_key(&last));
            if let Some(element) = result.last() {
                last = field(element, "ref").to_owned();
                assert_eq!(view.targets[&last].handle, format!("h{}", size - 1));
                assert_eq!(element["actions"], json!(["click", "keys"]));
            }
        }
        assert!(node_query(1001).is_err());
        assert!(node_query(usize::MAX).is_err());
        Ok(())
    }

    #[test]
    fn malformed_or_retired_tail_does_not_publish_partial_handles() {
        let mut view = Observation::default();
        let rows = vec![json!({"disabled":false,"editable":true,"input_type":"password"}); 1000];
        let mut handles = properties(rows.len());
        assert!(view
            .bind(31, &handles, &rows, true, |id| id != "h999")
            .is_err());
        handles[999]["value"]["guid"] = "h0".into();
        assert!(view.bind(31, &handles, &rows, true, |_| true).is_err());
        assert!(view
            .bind(31, &handles[..999], &rows, true, |_| true)
            .is_err());
        assert_eq!(view.count(), 0);
        assert_eq!(view.counter, 0);
        assert!(!view.login);
    }
}
