mod downloads;
pub use downloads::BrowserDownload;
mod trace;
pub(super) use trace::Signal;
pub use trace::{TraceArchive, TraceControl};

use super::{field, settings, transport::Driver};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod popups;

const INVALID: &str = "Unexpected Playwright response.";
const LIMIT: usize = 4096;
pub(super) const LOAD_STATES: &[&str] = &["commit", "domcontentloaded", "load", "networkidle"];

#[derive(Debug)]
pub(super) enum PageFailure {
    Stale,
    Unconfirmed,
}

impl std::fmt::Display for PageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Browser page operation did not complete.")
    }
}

impl std::error::Error for PageFailure {}

pub(super) fn guid(value: &Value) -> Result<String> {
    let id = field(value, "guid");
    ensure!(!id.is_empty() && id.len() <= 256, INVALID);
    Ok(id.to_owned())
}

#[derive(Default)]
pub(super) struct Page {
    pub frame: String,
    pub url: String,
    pub epoch: u64,
    context: String,
    opener: Option<String>,
    load_states: HashSet<&'static str>,
}

impl Page {
    pub fn loaded(&self, state: &str) -> bool {
        self.load_states.contains(state)
    }

    fn lifecycle(&mut self, value: &Value, add: bool) -> Result<()> {
        let state = LOAD_STATES
            .iter()
            .copied()
            .find(|name| value == *name)
            .context(INVALID)?;
        if add {
            self.load_states.insert(state);
        } else {
            self.load_states.remove(state);
        }
        Ok(())
    }
}

fn new_epoch() -> Result<u64> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("Missing browser identity"))?;
    Ok((u64::from_le_bytes(bytes) >> 12) + 1)
}

#[derive(Default)]
struct Events {
    chromium: String,
    context: String,
    contexts: HashSet<String>,
    frames: HashMap<String, Page>,
    pages: HashMap<String, Page>,
    requests: HashMap<String, String>,
    routes: HashMap<String, String>,
    dialogs: HashMap<String, String>,
    elements: HashSet<String>,
    closed: bool,
}

impl Events {
    fn register(&mut self, parent: &str, params: &Value, intercept: bool) -> Result<()> {
        let id = guid(params)?;
        let init = &params["initializer"];
        match field(params, "type") {
            "Playwright" => self.chromium = guid(&init["chromium"])?,
            "BrowserContext" => {
                self.contexts.insert(id);
            }
            "Frame" if self.contexts.contains(parent) && init["parentFrame"].is_null() => {
                ensure!(self.frame_mut(&id).is_none(), INVALID);
                let mut frame = Page {
                    frame: id.clone(),
                    context: parent.to_owned(),
                    url: field(init, "url").to_owned(),
                    ..Page::default()
                };
                if let Some(states) = init.get("loadStates") {
                    let states = states.as_array().context(INVALID)?;
                    ensure!(states.len() <= LOAD_STATES.len(), INVALID);
                    for state in states {
                        frame.lifecycle(state, true)?;
                    }
                    ensure!(frame.load_states.len() == states.len(), INVALID);
                }
                self.frames.insert(id, frame);
            }
            "Page" if self.contexts.contains(parent) && init["isClosed"] != true => {
                ensure!(!self.pages.contains_key(&id), INVALID);
                let frame = guid(&init["mainFrame"])?;
                let mut page = self.frames.remove(&frame).context(INVALID)?;
                ensure!(page.context == parent, INVALID);
                page.epoch = new_epoch()?;
                page.opener = guid(&init["opener"]).ok().filter(|opener| {
                    parent == self.context
                        && self
                            .pages
                            .get(opener)
                            .is_some_and(|page| page.context == parent)
                });
                self.pages.insert(id, page);
            }
            "ElementHandle" => {
                self.elements.insert(id);
            }
            "Dialog" => {
                if let Ok(page) = guid(&init["page"]) {
                    self.dialogs.insert(id, page);
                }
            }
            "Request" if intercept => {
                self.requests.insert(id, field(init, "url").to_owned());
            }
            "Route" if intercept => {
                let request = guid(&init["request"])?;
                self.routes
                    .insert(id, self.requests.remove(&request).unwrap_or_default());
            }
            _ => (),
        }
        ensure!(
            self.contexts.len() <= 16
                && self.pages.len() <= 256
                && self.frames.len() <= LIMIT
                && self.elements.len() <= LIMIT
                && self.routes.len() <= LIMIT
                && self.requests.len() <= LIMIT
                && self.dialogs.len() <= LIMIT,
            "Browser object limit reached."
        );
        Ok(())
    }

    fn disposed(&mut self, id: &str) {
        if !self.context.is_empty() && self.context == id {
            self.closed = true;
        }
        self.contexts.remove(id);
        if let Some(page) = self.pages.values_mut().find(|p| p.frame == id) {
            page.frame.clear();
            page.load_states.clear();
        }
        if self.pages.remove(id).is_some() {
            for page in self.pages.values_mut() {
                if page.opener.as_deref() == Some(id) {
                    page.opener = None;
                }
            }
        }
        self.frames.remove(id);
        self.elements.remove(id);
        self.requests.remove(id);
        self.routes.remove(id);
        self.dialogs.remove(id);
    }

    fn next_popup(&self, assigned: &HashSet<String>, local_only: bool) -> Option<(String, String)> {
        if self.closed || self.context.is_empty() {
            return None;
        }
        self.pages.iter().find_map(|(id, page)| {
            let parent = page.opener.as_ref()?;
            (page.context == self.context
                && !assigned.contains(id)
                && assigned.contains(parent)
                && self.pages.get(parent)?.context == self.context
                && (!local_only || super::loopback(&page.url))
                && settings::navigation(&page.url).is_ok())
            .then(|| (id.clone(), parent.clone()))
        })
    }

    fn frame_mut(&mut self, id: &str) -> Option<&mut Page> {
        self.pages
            .values_mut()
            .find(|page| page.frame == id)
            .or_else(|| self.frames.get_mut(id))
    }

    fn loadstate(&mut self, id: &str, params: &Value) -> Result<()> {
        if let Some(frame) = self.frame_mut(id) {
            ensure!(params.as_object().is_some_and(|p| p.len() == 1), INVALID);
            match (params.get("add"), params.get("remove")) {
                (Some(value), None) => frame.lifecycle(value, true)?,
                (None, Some(value)) => frame.lifecycle(value, false)?,
                _ => anyhow::bail!(INVALID),
            }
        }
        Ok(())
    }

    fn navigate(&mut self, id: &str, params: &Value) -> Result<()> {
        if let Some(page) = self.frame_mut(id) {
            if params.get("error").is_some() {
                return Ok(());
            }
            let url = params["url"].as_str().context(INVALID)?;
            let new_document = params.get("newDocument").is_some();
            if new_document {
                ensure!(params["newDocument"].is_object(), INVALID);
                page.load_states.retain(|state| *state == "commit");
            }
            if new_document || page.url != url {
                page.epoch = new_epoch()?;
            }
            page.url = url.to_owned();
        }
        Ok(())
    }
}

pub(super) struct Wire {
    pub driver: Driver,
    next: u64,
    pending: HashSet<u64>,
    events: Events,
    accept: bool,
    intercept: bool,
    local_only: bool,
    attached: bool,
    managed: bool,
    assigned: HashSet<String>,
    downloads: downloads::Downloads,
    tracing: trace::Tracing,
}

impl Wire {
    pub fn new(driver: Driver, selection: &Value, local_only: bool) -> Self {
        Self {
            driver,
            next: 0,
            pending: HashSet::new(),
            events: Events::default(),
            accept: selection["dialog_policy"] == "auto_accept",
            intercept: local_only || selection["allow_private_urls"] == false,
            local_only,
            attached: selection["mode"] == "cdp",
            managed: selection["mode"] == "managed",
            assigned: HashSet::new(),
            downloads: Default::default(),
            tracing: Default::default(),
        }
    }
    pub fn page(&self, id: &str) -> Option<&Page> {
        self.events.pages.get(id)
    }
    pub fn next_popup(&self) -> Option<(String, String)> {
        if !self.managed {
            return None;
        }
        self.events.next_popup(&self.assigned, self.local_only)
    }
    pub fn element(&self, id: &str) -> bool {
        self.events.elements.contains(id)
    }
    pub async fn dispose_element(&mut self, id: &str) -> Result<()> {
        if self.events.elements.remove(id) {
            self.dispatch(id, "dispose", json!({})).await?;
        }
        Ok(())
    }
    pub fn live(&self) -> bool {
        !self.events.closed
    }
    pub fn context(&self) -> String {
        self.events.context.clone()
    }
    pub async fn initialize(&mut self) -> Result<String> {
        let reply = self
            .call("", "initialize", json!({"sdkLanguage":"python"}))
            .await?;
        ensure!(
            guid(&reply["playwright"])? == "Playwright" && !self.events.chromium.is_empty(),
            INVALID
        );
        Ok(self.events.chromium.clone())
    }

    pub async fn bind(&mut self, context: String) -> Result<()> {
        ensure!(
            self.events.contexts.len() == 1 && self.events.contexts.contains(&context),
            INVALID
        );
        self.events.context = context.clone();
        if self.attached {
            return Ok(());
        }
        self.listen(&context).await
    }

    pub async fn scope(&mut self, page: &str) -> Result<()> {
        ensure!(
            self.events
                .pages
                .get(page)
                .is_some_and(|p| p.context == self.events.context)
                && self.assigned.insert(page.to_owned()),
            INVALID
        );
        if self.attached {
            self.listen(page).await?;
        }
        Ok(())
    }

    async fn listen(&mut self, context: &str) -> Result<()> {
        if self.intercept {
            self.call(
                context,
                "setNetworkInterceptionPatterns",
                json!({"patterns":[{"glob":"**/*"}]}),
            )
            .await?;
        }
        self.call(
            context,
            "updateSubscription",
            json!({"event":"dialog","enabled":true}),
        )
        .await?;
        Ok(())
    }

    async fn send(&mut self, id: &str, method: &str, params: Value) -> Result<u64> {
        self.next = self.next.checked_add(1).context(INVALID)?;
        ensure!(self.next < 1 << 53, INVALID);
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        self.driver
            .send(
                &json!({"id":self.next,"guid":id,"method":method,"params":params,
            "metadata":{"internal":!self.user_step(method),"apiName":method,"wallTime":time}}),
            )
            .await?;
        Ok(self.next)
    }

    pub async fn dispatch(&mut self, id: &str, method: &str, params: Value) -> Result<()> {
        ensure!(self.pending.len() < LIMIT, INVALID);
        let seq = self.send(id, method, params).await?;
        self.pending.insert(seq);
        Ok(())
    }

    pub async fn event(&mut self, msg: Value) -> Result<()> {
        if let Some(seq) = msg["id"].as_u64() {
            ensure!(self.pending.remove(&seq), INVALID);
            return Ok(());
        }
        let sender = msg["guid"].as_str().context(INVALID)?;
        let params = &msg["params"];
        match msg["method"].as_str().context(INVALID)? {
            "__create__" => {
                self.events.register(sender, params, self.intercept)?;
                self.track_artifact(sender, params)?;
                self.track_trace(params)?;
            }
            "download" if self.downloads_enabled() => self.download(sender, params).await?,
            "__dispose__" | "close" => {
                self.forget_artifact(sender);
                self.assigned.remove(sender);
                self.events.disposed(sender)
            }
            "navigated" => self.events.navigate(sender, params)?,
            "loadstate" => self.events.loadstate(sender, params)?,
            "requestFinished" | "requestFailed" => {
                self.events.requests.remove(&guid(&params["request"])?);
            }
            "dialog" => {
                let dialog = guid(&params["dialog"])?;
                let seen = self
                    .events
                    .dialogs
                    .remove(&dialog)
                    .is_some_and(|id| self.assigned.contains(&id));
                if self.attached && !seen {
                    return Ok(());
                }
                let method = if sender == self.events.context && self.accept && seen {
                    "accept"
                } else {
                    "dismiss"
                };
                self.dispatch(&dialog, method, json!({})).await?;
            }
            "route" => {
                let route = guid(&params["route"])?;
                let url = self.events.routes.remove(&route).unwrap_or_default();
                if self.intercept
                    && (if self.attached {
                        self.assigned.contains(sender)
                    } else {
                        sender == self.events.context
                    })
                    && (if self.local_only {
                        super::loopback(&url)
                    } else {
                        settings::permitted(&url, false).await
                    })
                {
                    self.dispatch(&route, "continue", json!({"isFallback":false}))
                        .await?;
                } else {
                    self.dispatch(&route, "abort", json!({"errorCode":"blockedbyclient"}))
                        .await?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    pub async fn call(&mut self, id: &str, method: &str, params: Value) -> Result<Value> {
        let mut reply = self.reply(id, method, params).await?;
        if self.managed && page_error(&reply) {
            match method {
                "evaluateExpression"
                | "evaluateExpressionHandle"
                | "getPropertyList"
                | "dispose"
                | "screenshot" => anyhow::bail!(PageFailure::Stale),
                "goBack" | "goForward" | "reload" | "title" | "selectOption"
                | "setViewportSize" | "bringToFront" => anyhow::bail!(PageFailure::Unconfirmed),
                _ => (),
            }
        }
        ensure!(
            reply.get("error").is_none(),
            "Playwright could not confirm the browser operation."
        );
        Ok(reply["result"].take())
    }

    fn owns_document(&self, page: &str, epoch: u64) -> bool {
        self.live()
            && self.managed
            && self.assigned.contains(page)
            && self
                .page(page)
                .is_some_and(|p| p.context == self.events.context && p.epoch == epoch)
    }

    pub fn managed_frame(&self, page: &str, frame: &str) -> Option<&Page> {
        self.page(page).filter(|current| {
            !frame.is_empty()
                && current.frame == frame
                && self.owns_document(page, current.epoch)
                && (!self.local_only || super::loopback(&current.url))
        })
    }

    pub async fn input_confirmed(
        &mut self,
        page: &str,
        epoch: u64,
        element: &str,
        method: &str,
        params: Value,
    ) -> Result<bool> {
        if matches!(method, "click" | "press") {
            self.begin_downloads(page, epoch);
        }
        let reply = self.reply(element, method, params).await?;
        if reply.get("error").is_none() {
            self.finish_downloads(std::time::Duration::from_millis(60))
                .await?;
            return Ok(true);
        }
        ensure!(
            matches!(method, "click" | "press" | "fill" | "hover"),
            INVALID
        );
        if !action_timeout(&reply) || !self.owns_document(page, epoch) || !self.element(element) {
            ensure!(self.managed && page_error(&reply), INVALID);
            anyhow::bail!(PageFailure::Unconfirmed);
        }
        ensure!(
            !self.finish_downloads(std::time::Duration::ZERO).await?,
            INVALID
        );
        let frame = self.page(page).context(INVALID)?.frame.clone();
        let check = self.call(&frame, "title", json!({})).await?;
        ensure!(check["value"].is_string(), INVALID);
        ensure!(
            self.owns_document(page, epoch) && self.page(page).is_some_and(|p| p.frame == frame),
            PageFailure::Unconfirmed
        );
        Ok(false)
    }

    async fn reply(&mut self, id: &str, method: &str, params: Value) -> Result<Value> {
        let seq = self.send(id, method, params).await?;
        self.pending.insert(seq);
        loop {
            let msg = self.driver.recv().await?;
            if msg["id"].as_u64() == Some(seq) {
                ensure!(self.pending.remove(&seq), INVALID);
                return Ok(msg);
            }
            self.event(msg).await?;
        }
    }
}

fn action_timeout(reply: &Value) -> bool {
    page_error(reply) && reply["error"]["error"]["name"] == "TimeoutError"
}

fn page_error(reply: &Value) -> bool {
    let error = &reply["error"]["error"];
    let name = field(error, "name");
    matches!(name, "Error" | "TimeoutError" | "TargetClosedError")
        && reply.as_object().is_some_and(|row| {
            row.keys()
                .all(|key| matches!(key.as_str(), "id" | "error" | "log"))
        })
        && reply["id"].as_u64().is_some_and(|id| id > 0)
        && reply["error"].as_object().is_some_and(|e| e.len() == 1)
        && error.as_object().is_some_and(|e| {
            e.keys()
                .all(|key| matches!(key.as_str(), "name" | "message" | "stack"))
        })
        && error["message"].as_str().is_some_and(|m| !m.is_empty())
        && error.get("stack").is_none_or(Value::is_string)
        && (name == "TargetClosedError" && reply.get("log").is_none()
            || reply["log"]
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)))
}

#[cfg(test)]
mod action_tests {
    use super::*;

    #[test]
    fn only_main_frame_lifecycle_events_can_satisfy_a_page_wait() -> Result<()> {
        let mut events = Events::default();
        events.contexts.insert("context".into());
        let start = "http://127.0.0.1:1/start";
        let step = "http://127.0.0.1:1/step";
        let finish = "http://127.0.0.1:1/finish";
        events.register(
            "context",
            &json!({"type":"Frame","guid":"main","initializer":{
                "url":start,"loadStates":["commit","domcontentloaded"]
            }}),
            false,
        )?;
        events.loadstate("main", &json!({"add":"load"}))?;
        events.register(
            "context",
            &json!({"type":"Page","guid":"page","initializer":{
                "mainFrame":{"guid":"main"}
            }}),
            false,
        )?;
        events.register(
            "page",
            &json!({"type":"Frame","guid":"child","initializer":{
                "parentFrame":{"guid":"main"},"url":finish,"loadStates":["load"]
            }}),
            false,
        )?;
        events.loadstate("child", &json!({"add":"networkidle"}))?;
        events.navigate("child", &json!({"url":step}))?;
        let old = events.pages["page"].epoch;
        assert_eq!(events.pages["page"].url, start);
        assert!(!events.pages["page"].loaded("networkidle"));
        assert!(events.pages["page"].loaded("domcontentloaded"));
        events.navigate("main", &json!({"url":step}))?;
        let next = events.pages["page"].epoch;
        assert_ne!(next, old);
        assert!(events.pages["page"].loaded("load"));
        events.navigate(
            "main",
            &json!({"url":finish,"newDocument":{},"error":"aborted"}),
        )?;
        assert_eq!(events.pages["page"].url, step);
        events.navigate("main", &json!({"url":finish,"newDocument":{}}))?;
        assert_ne!(events.pages["page"].epoch, next);
        assert!(!events.pages["page"].loaded("load"));
        assert!(!events.pages["page"].loaded("domcontentloaded"));
        events.loadstate("main", &json!({"add":"load"}))?;
        assert!(events.pages["page"].loaded("load"));
        events.loadstate("main", &json!({"remove":"load"}))?;
        assert!(!events.pages["page"].loaded("load"));
        Ok(())
    }

    #[test]
    fn frame_evidence_rejects_mixed_events_and_foreign_contexts() -> Result<()> {
        let mut events = Events::default();
        events.contexts.insert("owner".into());
        events.contexts.insert("foreign".into());
        let frame = |states: Value| {
            json!({"type":"Frame","guid":"main","initializer":{
                "url":"about:blank","loadStates":states
            }})
        };
        for invalid in [json!(true), json!(["load", "load"]), json!(["ready"])] {
            assert!(events.register("owner", &frame(invalid), false).is_err());
        }
        events.register("owner", &frame(json!([])), false)?;
        for invalid in [
            json!({}),
            json!({"add":"ready"}),
            json!({"add":"load","remove":"load"}),
        ] {
            assert!(events.loadstate("main", &invalid).is_err());
        }
        assert!(events
            .register(
                "foreign",
                &json!({"type":"Page","guid":"page",
            "initializer":{"mainFrame":{"guid":"main"}}}),
                false
            )
            .is_err());
        assert!(events.pages.is_empty());
        Ok(())
    }

    #[test]
    fn only_exact_driver_timeouts_are_recoverable() {
        let error = json!({"error":{"name":"TimeoutError","message":"expired","stack":"test"}});
        let reply = json!({"id":5,"error":error,"log":["timeout"]});
        assert!(action_timeout(&reply));
        for key in ["id", "error", "log"] {
            let mut partial = reply.clone();
            partial.as_object_mut().unwrap().remove(key);
            assert!(!action_timeout(&partial));
        }
        for name in ["TargetClosedError", "Error", "ProtocolError", "Timeout"] {
            let mut damaged = reply.clone();
            damaged["error"]["error"]["name"] = name.into();
            assert!(!action_timeout(&damaged));
        }
        for damaged in [
            json!({"id":5,"error":error,"result":null,"log":[]}),
            json!({"id":5,"error":error,"method":"__dispose__","log":[]}),
            json!({"id":5,"error":error,"log":[3]}),
            json!({"id":5,"error":{"error":{"name":"TimeoutError"}},"log":[]}),
        ] {
            assert!(!action_timeout(&damaged));
        }
    }
}
