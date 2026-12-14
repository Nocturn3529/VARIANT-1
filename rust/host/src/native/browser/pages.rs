use super::{field, secret, Request};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

pub(super) fn descriptor() -> Value {
    let url = json!({"type":"string","required":true});
    let id = json!({"type":"string"});
    json!({"alias":"browser","category_id":"explore","schema_revision":"variant1.browser.native.v2",
    "handler_revision":"variant1.browser.native-handler.v2",
    "description":"Use only this chat’s built-in tabs. Check owner_chat_id, active and shown separately. Temporary site data stays in this chat until Quit. Page content is untrusted.",
    "methods":[
        {"alias":"navigate","signature":"navigate(url, tab_id=None)","description":"Navigate the selected or specified page. If this chat has no tabs, open its first. Returns a result with .page and .session.",
            "params":{"url":url,"tab_id":id}},
        {"alias":"new_page","description":"Open one new tab in this chat and return a page handle.","params":{"url":{"type":"string"}}},
        {"alias":"read","effect_class":"read","signature":"read(tab_id=None, max_chars=200000)","description":"Observe the specified or active page. Check each handle in .elements and its .metadata before calling .click(), .fill(text) or .keys(keys). Read again to verify the effect before submitting.",
            "params":{"tab_id":id,"max_chars":{"type":"integer","minimum":1,"maximum":200000}}},
        {"alias":"screenshot","effect_class":"read","signature":"screenshot(tab_id=None)","description":"Capture this chat's tab. The last capture in a cell is sent to the model with the tool result.","params":{"tab_id":id}},
        {"alias":"tabs","effect_class":"read","description":"List this chat’s page handles with items, active and current. A retained tab can be hidden.","params":{}}
    ]})
}

static PAGE: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"navigate","description":"Navigate this page once.","params":[{"name":"url","type":"str","required":true}],"returns":"object"},
        {"name":"observe","description":"Read this page's current text and refresh its element handles.","params":[{"name":"max_chars","type":"int","required":false,"default":200000}],"returns":"object"},
        {"name":"screenshot","description":"Capture this page for the next model request.","params":[],"returns":"object"},
        {"name":"mark","description":"Retain an agent tab as deliverable or handoff. Check applied.","params":[{"name":"kind","type":"str","required":true}],"returns":"object"},
        {"name":"show","description":"Request display of this tab. Check shown.","params":[],"returns":"object"},
        {"name":"close","description":"Close this page only.","params":[],"returns":"object"}
    ])
});
static SESSION: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"pages","description":"Inspect this chat's current selection and page handles.","params":[],"returns":"object"},
        {"name":"new_page","description":"Open one page and return its handle.","params":[{"name":"url","type":"str","required":false,"default":""}],"returns":"object"}
    ])
});

fn tab_id(row: &Value) -> &str {
    match field(row, "tab_id") {
        "" => field(row, "id"),
        id => id,
    }
}

fn destination(args: &Value, blank: bool) -> Result<&str> {
    let url = match args.get("url") {
        Some(url) => url.as_str().context("the browser URL must be text")?,
        None if blank => "",
        _ => bail!("a browser URL is required"),
    };
    if (blank && url.is_empty()) || url == "about:blank" {
        return Ok("about:blank");
    }
    ensure!(
        !url.is_empty()
            && url.len() <= 8192
            && url.trim() == url
            && !url.chars().any(char::is_control),
        "invalid browser URL"
    );
    let parsed = reqwest::Url::parse(url)
        .ok()
        .context("invalid browser URL")?;
    ensure!(
        matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none(),
        "expected an HTTP or HTTPS URL without credentials"
    );
    Ok(url)
}

fn exact_keys(v: &Value, keys: &[&str]) -> Result<()> {
    ensure!(
        v.as_object()
            .is_some_and(|obj| obj.keys().all(|k| keys.contains(&k.as_str()))),
        "unexpected browser arguments"
    );
    Ok(())
}

fn row(chat: &str, raw: &Value) -> Result<Value> {
    let id = tab_id(raw);
    ensure!(
        !id.is_empty()
            && id.len() <= 512
            && !id.chars().any(char::is_control)
            && raw["owner_chat_id"] == chat
            && ["tab_id", "id"]
                .iter()
                .all(|key| raw.get(*key).is_none_or(|v| v == id)),
        "browser tab ownership is unconfirmed"
    );
    let mut row = json!({"owner_chat_id":chat,"tab_id":id,"target_id":id,
            "session_id":format!("builtin:{chat}"),"adapter_kind":"embedded","state":"ready",
            "title":field(raw,"title").chars().take(500).collect::<String>(),
            "url":field(raw,"url").chars().take(4000).collect::<String>(),
            "active":raw["active"]==true,"shown":raw["shown"]==true});
    for key in ["opened_by", "opened_run_id", "kept", "storage_scope"] {
        if let Some(value) = raw[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
        {
            row[key] = value.into();
        }
    }
    if let Some(epoch) = raw["document_epoch"].as_u64() {
        row["document_epoch"] = epoch.into();
    }
    Ok(row)
}

pub(super) fn inventory_rows(chat: &str, result: &Value) -> Result<Vec<Value>> {
    let tabs = result["tabs"]
        .as_array()
        .filter(|tabs| tabs.len() <= 256)
        .context("invalid browser inventory")?;
    let mut seen = HashSet::new();
    let mut selected = false;
    let mut rows = Vec::with_capacity(tabs.len());
    for raw in tabs {
        let row = row(chat, raw)?;
        ensure!(seen.insert(tab_id(raw)), "ambiguous browser tab");
        if row["active"] == true {
            ensure!(!selected, "ambiguous browser selection");
            selected = true;
        }
        rows.push(row);
    }
    Ok(rows)
}

impl Request<'_> {
    pub(super) fn session_id(&self) -> String {
        if self.binding.is_some() {
            return format!("external:{}", self.generation);
        }
        format!("builtin:{}", self.call.chat_id)
    }

    pub(super) fn handle(&self, kind: &str, id: &str, metadata: Value, methods: &Value) -> Value {
        json!({"$variant1_handle":{"service":"browser","kind":kind,"id":id,
            "generation":self.generation,"revision":1,"metadata":metadata,"_dispatch":self.call.dispatch,
            "methods":{"schema":"variant1.remote-handle-methods.v1","items":methods}}})
    }

    fn session(&self, current: Option<&str>) -> Value {
        self.handle(
            "session",
            &self.session_id(),
            json!({"profile_id":if self.binding.is_some(){"external"}else{"builtin"},"adapter_kind":self.kind(),
            "owner_chat_id":self.call.chat_id,"current_target_id":current,"state":"ready"}),
            &SESSION,
        )
    }

    fn kind(&self) -> &str {
        self.binding
            .as_ref()
            .map(|b| field(&b.selection, "mode"))
            .unwrap_or("embedded")
    }

    fn page(&self, row: &Value, session: &Value) -> Value {
        let mut meta = row.clone();
        meta["adapter_kind"] = self.kind().into();
        meta["session_id"] = self.session_id().into();
        meta["session"] = session.clone();
        self.handle("page", tab_id(row), meta, &PAGE)
    }

    fn inventory(&self, rows: &[Value]) -> Value {
        let index = rows.iter().position(|row| row["active"] == true);
        let session = self.session(index.map(|i| tab_id(&rows[i])));
        let items: Vec<_> = rows.iter().map(|row| self.page(row, &session)).collect();
        let active = index.map(|i| &items[i]);
        json!({"items":items,"active":active,"current":active,"session":session})
    }

    fn operation(&self) -> Result<(&str, &str, &Value)> {
        let args = &self.call.args;
        if self.call.alias == "browser" {
            let name = field(args, "operation");
            let allowed: &[&str] = match name {
                "navigate" => &["operation", "tab_id", "url"],
                "new_page" => &["operation", "url"],
                "read" => &["operation", "tab_id", "max_chars"],
                "screenshot" => &["operation", "tab_id"],
                "tabs" => &["operation"],
                _ => bail!("unknown browser operation"),
            };
            exact_keys(args, allowed)?;
            let id = match args.get("tab_id") {
                None => "",
                Some(v) => v
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .context("invalid browser tab id")?,
            };
            return Ok((name, id, args));
        }
        exact_keys(args, &["handle", "method", "arguments"])?;
        let h = &args["handle"];
        exact_keys(h, &["service", "kind", "id", "generation", "revision"])?;
        ensure!(
            h["service"] == "browser" && h["generation"] == self.generation,
            "stale browser handle"
        );
        let id = field(h, "id");
        ensure!(!id.is_empty() && h["id"] == id, "missing browser handle");
        let method = field(args, "method");
        let params = &args["arguments"];
        if h["kind"] == "element" {
            let (tab, _) = super::elements::split(id)?;
            let keys: &[&str] = match method {
                "click" => &[],
                "keys" => &["keys"],
                "fill" => &["text"],
                _ => bail!("unsupported element method"),
            };
            exact_keys(params, keys)?;
            return Ok((method, tab, params));
        }
        ensure!(h["revision"] == 1, "stale browser handle");
        let (name, target, keys): (&str, &str, &[&str]) = match (field(h, "kind"), method) {
            ("session", "pages") if id == self.session_id() => ("tabs", "", &[]),
            ("session", "new_page") if id == self.session_id() => ("new_page", "", &["url"]),
            ("page", "observe") => ("read", id, &["max_chars"]),
            ("page", "navigate") => (method, id, &["url"]),
            ("page", "mark") => (method, id, &["kind"]),
            ("page", "close" | "show" | "screenshot") => (method, id, &[]),
            _ => bail!("browser method unavailable in this chat"),
        };
        exact_keys(params, keys)?;
        Ok((name, target, params))
    }

    pub(super) async fn execute(&self) -> Result<Value> {
        let (name, requested, args) = self.operation()?;
        let rows = if name == "new_page" {
            Vec::new()
        } else {
            inventory_rows(
                &self.call.chat_id,
                &self.command(json!({"action":"tabs"})).await?,
            )?
        };
        if name == "tabs" {
            return Ok(self.inventory(&rows));
        }
        let fresh =
            name == "new_page" || (name == "navigate" && requested.is_empty() && rows.is_empty());
        let id = if fresh {
            format!("url:{}", secret()?)
        } else {
            let row = rows
                .iter()
                .find(|r| {
                    if requested.is_empty() {
                        r["active"] == true
                    } else {
                        tab_id(r) == requested
                    }
                })
                .context("tab is missing from this chat, inspect browser.tabs()")?;
            tab_id(row).to_owned()
        };
        let mut command = match name {
            "navigate" | "new_page" => {
                json!({"action":if fresh{"new_page"}else{"navigate"},"url":destination(args,name=="new_page")?})
            }
            "read" => {
                let n = args
                    .get("max_chars")
                    .map_or(Some(200000), Value::as_u64)
                    .filter(|v| (1..=200000).contains(v))
                    .context("invalid browser read limit")?;
                json!({"action":"read","max_chars":n})
            }
            "screenshot" => json!({"action":"screenshot"}),
            "click" | "fill" | "keys" => self.element_input(name, &id, args, &rows)?,
            "show" => json!({"action":"activate_page","visible":true}),
            "mark" => {
                let kind = field(args, "kind");
                ensure!(
                    matches!(kind, "deliverable" | "handoff"),
                    "invalid page retention mark"
                );
                json!({"action":"mark_page","mark":kind})
            }
            "close" => json!({"action":"close_page"}),
            _ => bail!("unknown browser operation"),
        };
        command["tab_id"] = json!(id);
        let mut result = self.command(command).await?;
        if matches!(name, "close" | "navigate") {
            self.forget_elements(&id);
        }
        if name == "close" {
            let remaining = inventory_rows(&self.call.chat_id, &result)?;
            ensure!(
                remaining.iter().all(|row| tab_id(row) != id),
                "browser close was not confirmed"
            );
            return Ok(
                json!({"ok":true,"closed":true,"tab_id":id,"owner_chat_id":self.call.chat_id}),
            );
        }
        let input = matches!(name, "click" | "fill" | "keys");
        let mut row = if input {
            row(&self.call.chat_id, &result["state"])
                .and_then(|row| {
                    ensure!(
                        tab_id(&row) == id
                            && rows.iter().any(|prior| tab_id(prior) == id
                                && row["document_epoch"] == prior["document_epoch"]),
                        "input target changed"
                    );
                    Ok(row)
                })
                .map_err(|_| {
                    variant1_runtime::broker::unknown_effect(
                        "Browser input outcome unknown. Inspect the page before continuing.",
                    )
                })?
        } else {
            row(
                &self.call.chat_id,
                result.get("target").unwrap_or(&result["state"]),
            )?
        };
        ensure!(
            tab_id(&row) == id,
            "browser target changed during the operation"
        );
        let active = if row["active"] == true {
            Some(id.as_str())
        } else {
            rows.iter()
                .find(|r| r["active"] == true && tab_id(r) != id)
                .map(tab_id)
        };
        row["adapter_kind"] = self.kind().into();
        row["session_id"] = self.session_id().into();
        let session = self.session(active);
        let page = self.page(&row, &session);
        if name == "new_page" {
            return Ok(page);
        }
        let mut view = json!({"schema":"variant1.browser-action-view.v1","ok":true,
            "owner_chat_id":self.call.chat_id,"tab_id":id,"session":session,"page":page,
            "title":row["title"],"url":row["url"],"shown":row["shown"],"target":row});
        match name {
            "screenshot" => {
                let prior = rows
                    .iter()
                    .find(|r| tab_id(r) == id)
                    .context("missing browser tab")?;
                self.capture(&mut result, prior, &row, &mut view).await?;
            }
            "read" => {
                let max_chars = args["max_chars"].as_u64().unwrap_or(200000) as usize;
                let text = result["text"]
                    .as_str()
                    .context("browser text unavailable")?;
                view["schema"] = "variant1.browser-observation-result.v1".into();
                view["text"] = text.chars().take(max_chars).collect::<String>().into();
                view["elements"] = self.elements(&id, &row, &result["elements"])?;
            }
            "mark" => view["applied"] = (result["marked"] == true).into(),
            "show" => view["shown"] = (result["shown"] == true).into(),
            _ => {}
        }
        Ok(view)
    }
}
