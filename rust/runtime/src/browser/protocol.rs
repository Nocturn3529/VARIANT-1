use super::{field, settings, transport::Driver};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod popups;

const INVALID: &str = "Unexpected Playwright response.";
const LIMIT: usize = 4096;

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
    frames: HashMap<String, String>,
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
            "Frame" => {
                if self.contexts.contains(parent) {
                    self.frames.insert(id, field(init, "url").to_owned());
                }
            }
            "Page" if self.contexts.contains(parent) && init["isClosed"] != true => {
                ensure!(!self.pages.contains_key(&id), INVALID);
                let frame = guid(&init["mainFrame"])?;
                let url = self.frames.remove(&frame).unwrap_or_default();
                let opener = guid(&init["opener"]).ok().filter(|opener| {
                    parent == self.context
                        && self
                            .pages
                            .get(opener)
                            .is_some_and(|page| page.context == parent)
                });
                self.pages.insert(
                    id,
                    Page {
                        frame,
                        url,
                        epoch: new_epoch()?,
                        context: parent.to_owned(),
                        opener,
                    },
                );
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

    fn navigate(&mut self, id: &str, params: &Value) -> Result<()> {
        let url = field(params, "url");
        if let Some(page) = self.pages.values_mut().find(|p| p.frame == id) {
            if !params["newDocument"].is_null() || page.url != url {
                page.epoch = new_epoch()?;
            }
            page.url = url.to_owned();
        } else if let Some(pending) = self.frames.get_mut(id) {
            *pending = url.to_owned();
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
            "metadata":{"internal":true,"apiName":method,"wallTime":time}}),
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
            "__create__" => self.events.register(sender, params, self.intercept)?,
            "__dispose__" | "close" => {
                self.assigned.remove(sender);
                self.events.disposed(sender)
            }
            "navigated" => self.events.navigate(sender, params)?,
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
        let seq = self.send(id, method, params).await?;
        self.pending.insert(seq);
        loop {
            let mut msg = self.driver.recv().await?;
            if msg["id"].as_u64() == Some(seq) {
                self.pending.remove(&seq);
                ensure!(
                    msg.get("error").is_none(),
                    "Playwright could not confirm the browser operation."
                );
                return Ok(msg["result"].take());
            }
            self.event(msg).await?;
        }
    }
}
