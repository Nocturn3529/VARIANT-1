mod popups;
mod preview;

use super::connect::milliseconds;
use super::elements::{capture, stale, Observation};
use super::protocol::{guid, PageFailure, Wire};
use super::{field, settings};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

struct Tab {
    page: String,
    run: String,
    mark: String,
    title: String,
    epoch: u64,
    observed: Observation,
    viewport: Option<Value>,
}

pub(super) struct Tabs {
    chat: String,
    options: Value,
    active: String,
    items: BTreeMap<String, Tab>,
}

impl Tabs {
    pub fn new(chat: String, options: Value) -> Self {
        Self {
            chat,
            options,
            active: String::new(),
            items: BTreeMap::new(),
        }
    }

    pub fn login_required(&self) -> bool {
        self.items
            .get(&self.active)
            .is_some_and(|t| t.observed.login)
    }

    fn visible(&self) -> bool {
        matches!(field(&self.options, "mode"), "personal" | "managed")
            && self.options["headed"] != false
    }

    fn row(&self, wire: &Wire, id: &str) -> Result<Value> {
        let tab = self.items.get(id).context("Missing browser tab.")?;
        let page = wire.page(&tab.page).context("Browser page closed.")?;
        let active = id == self.active;
        let url = if settings::navigation(&page.url).is_ok() {
            &page.url
        } else {
            ""
        };
        let mut row = json!({"owner_chat_id":self.chat,"id":id,"tab_id":id,"url":url,
            "title":tab.title,"active":active,"shown":active && self.visible(),
            "opened_by":if tab.run.is_empty(){"popup"}else{"agent"},"opened_run_id":tab.run,"kept":tab.mark,"document_epoch":page.epoch,
            "storage_scope":if self.options["mode"]=="cdp"{"attached"}else{"chat"}});
        if let Some(viewport) = &tab.viewport {
            row["viewport"] = viewport.clone();
        }
        Ok(row)
    }

    fn inventory(&self, wire: &Wire) -> Result<Value> {
        let rows = self
            .items
            .keys()
            .map(|id| self.row(wire, id))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"ok":true,"tabs":rows}))
    }

    async fn refresh(&mut self, wire: &mut Wire) -> Result<()> {
        let gone = self
            .items
            .iter()
            .filter(|(_, t)| wire.page(&t.page).is_none())
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in gone {
            if let Some(mut tab) = self.items.remove(&id) {
                tab.observed.clear(wire).await?;
            }
        }
        self.discover_popups(wire).await?;
        if !self.items.contains_key(&self.active) {
            self.active = self.items.keys().next_back().cloned().unwrap_or_default();
        }
        for tab in self.items.values_mut() {
            let Some(page) = wire.page(&tab.page) else {
                continue;
            };
            if page.epoch != tab.epoch {
                tab.epoch = page.epoch;
                tab.title.clear();
                tab.observed.clear(wire).await?;
            }
        }
        Ok(())
    }

    pub async fn recover_page(&mut self, wire: &mut Wire, cmd: &Value) -> Result<()> {
        ensure!(
            self.options["mode"] == "managed" && cmd["owner_chat_id"] == self.chat,
            "Browser scope changed."
        );
        let tab = self
            .items
            .get_mut(field(cmd, "tab_id"))
            .context("Missing browser tab.")?;
        wire.recover_page(&tab.page)?;
        tab.observed.expire(wire).await?;
        self.refresh(wire).await
    }

    async fn close(&mut self, wire: &mut Wire, id: &str) -> Result<()> {
        let tab = self.items.get_mut(id).context("Missing browser tab.")?;
        tab.observed.clear(wire).await?;
        if wire.page(&tab.page).is_some() {
            wire.call(&tab.page, "close", json!({})).await?;
            ensure!(
                wire.page(&tab.page).is_none(),
                "Page closure is unconfirmed."
            );
        }
        self.items.remove(id);
        self.refresh(wire).await
    }

    pub async fn disconnect(&mut self, wire: &mut Wire) -> Result<()> {
        while let Some(id) = self.items.keys().next().cloned() {
            self.close(wire, &id).await?;
        }
        Ok(())
    }

    async fn new_page(&mut self, wire: &mut Wire, id: &str, run: &str) -> Result<()> {
        ensure!(
            !self.items.contains_key(id) && self.items.len() < popups::PAGE_LIMIT,
            "Browser page unavailable."
        );
        let reply = wire.call(&wire.context(), "newPage", json!({})).await?;
        let page = guid(&reply["page"])?;
        ensure!(
            !self.items.values().any(|t| t.page == page),
            "Duplicate browser target."
        );
        let epoch = wire.page(&page).context("Page failed to open.")?.epoch;
        self.items.insert(
            id.to_owned(),
            Tab {
                page,
                run: run.to_owned(),
                mark: String::new(),
                epoch,
                title: String::new(),
                observed: Observation::default(),
                viewport: None,
            },
        );
        wire.scope(&self.items[id].page).await?;
        self.active = id.to_owned();
        Ok(())
    }

    async fn title(&mut self, wire: &mut Wire, id: &str) -> Result<()> {
        let tab = self.items.get_mut(id).context("Missing browser page.")?;
        let page = wire.page(&tab.page).context("Missing page.")?;
        let frame = page.frame.clone();
        let epoch = page.epoch;
        let title = wire.call(&frame, "title", json!({})).await?;
        if wire
            .page(&tab.page)
            .context(PageFailure::Unconfirmed)?
            .epoch
            == epoch
        {
            tab.title = field(&title, "value").chars().take(500).collect();
        }
        Ok(())
    }

    pub async fn execute(&mut self, wire: &mut Wire, cmd: &Value) -> Result<Value> {
        let action = field(cmd, "action");
        if matches!(action, "inspect_tabs" | "inspect_tab" | "preview_tab") {
            return self.inspect(wire, cmd).await;
        }
        if action == "set_viewport"
            && (self.options["mode"] != "managed" || cmd["owner_chat_id"] != self.chat)
        {
            return Ok(json!({"ok":false,"phase":"admission","code":"UNSUPPORTED_VIEWPORT"}));
        }
        let managed_wait =
            action == "wait" && (cmd["condition"] != "element" || cmd.get("backend_ref").is_some());
        if managed_wait && (self.options["mode"] != "managed" || cmd["owner_chat_id"] != self.chat)
        {
            return Ok(json!({"ok":false,"phase":"admission","code":"UNSUPPORTED_WAIT"}));
        }
        let url_wait = managed_wait && cmd["condition"] == "url";
        ensure!(
            cmd.get("include_html").is_none()
                || (self.options["mode"] == "managed"
                    && cmd["action"] == "read"
                    && cmd["include_html"].is_boolean()),
            "Invalid HTML request."
        );
        self.refresh(wire).await?;
        let run = field(cmd, "run_id");
        let id = field(cmd, "tab_id");
        match action {
            "tabs" => return self.inventory(wire),
            "cleanup_run" => {
                let ids = self
                    .items
                    .iter()
                    .filter(|(_, tab)| self.temporary(wire, tab, run))
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                for key in ids {
                    self.close(wire, &key).await?;
                }
                return self.inventory(wire);
            }
            "new_page" if self.items.contains_key(id) => {
                return Ok(json!({"ok":false,"phase":"admission","code":"DUPLICATE_TAB"}))
            }
            "new_page" if self.items.len() >= popups::PAGE_LIMIT => {
                return Ok(json!({"ok":false,"phase":"admission","code":"PAGE_LIMIT"}));
            }
            "new_page" => self.new_page(wire, id, run).await?,
            _ if !self.items.contains_key(id) => return Ok(stale()),
            "close_page" => {
                self.close(wire, id).await?;
                return self.inventory(wire);
            }
            _ => (),
        }
        let timeout = milliseconds(&self.options, "command_timeout_s");
        let exposed = self
            .items
            .values()
            .map(|t| t.observed.count())
            .sum::<usize>();
        let visible = self.visible();
        let tab = self.items.get_mut(id).context("Missing tab.")?;
        let page = wire.page(&tab.page).context("Page closed.")?;
        let check_document = action == "set_viewport"
            || super::controls::PAGE_ACTIONS.contains(&action)
            || (action == "screenshot" && cmd.get("document_epoch").is_some());
        if check_document && !url_wait && cmd["document_epoch"] != page.epoch {
            return Ok(stale());
        }
        let mut value = json!({});
        if !matches!(action, "new_page" | "navigate")
            && !settings::permitted(&page.url, self.options["allow_private_urls"] != false).await
        {
            return Ok(json!({"ok":false,"phase":"admission","code":"BLOCKED_URL"}));
        }
        match action {
            "new_page" | "navigate" => {
                let frame = page.frame.clone();
                tab.observed.clear(wire).await?;
                if wire
                    .navigate(
                        &tab.page,
                        &frame,
                        json!({"url":cmd["url"],"waitUntil":"domcontentloaded",
                    "timeout":milliseconds(&self.options,"navigation_timeout_s")}),
                    )
                    .await?
                {
                    value["attachment"] = true.into();
                }
            }
            "back" | "forward" | "reload" => {
                tab.observed.clear(wire).await?;
                value = super::controls::navigate(
                    wire,
                    &tab.page,
                    cmd,
                    milliseconds(&self.options, "navigation_timeout_s"),
                )
                .await?;
            }
            "wait" => value = super::controls::wait(wire, &tab.page, &tab.observed, cmd).await?,
            "set_viewport" => {
                let viewport = super::controls::viewport(cmd)?;
                tab.observed.expire(wire).await?;
                if !wire
                    .page(&tab.page)
                    .is_some_and(|p| cmd["document_epoch"] == p.epoch)
                {
                    return Ok(stale());
                }
                let size = json!({"width":viewport["width"],"height":viewport["height"]});
                wire.call(&tab.page, "setViewportSize", json!({"viewportSize":size}))
                    .await?;
                tab.viewport = Some(viewport.clone());
                value["value"] = json!({"viewport":viewport});
            }
            "activate_page" => {
                wire.call(&tab.page, "bringToFront", json!({})).await?;
                self.active = id.into();
                value["shown"] = visible.into();
            }
            "mark_page" => {
                tab.mark = field(cmd, "mark").to_owned();
                value["marked"] = true.into();
            }
            "read" => {
                let available =
                    3712usize.saturating_sub(exposed.saturating_sub(tab.observed.count()));
                let nodes =
                    (cmd["max_elements"].as_u64().unwrap_or(1000) as usize).min(available + 1);
                let max = cmd["max_chars"].as_u64().unwrap_or(200000) as usize;
                value = tab
                    .observed
                    .read(
                        wire,
                        &tab.page,
                        max,
                        nodes,
                        cmd["include_html"] == true,
                        self.options["mode"] == "managed",
                    )
                    .await?;
                if tab.observed.count() > available {
                    tab.observed.expire(wire).await?;
                    return Ok(json!({"ok":false,"phase":"admission","code":"OBSERVATION_LIMIT"}));
                }
            }
            "screenshot" => value = capture(wire, &tab.page, timeout).await?,
            _ => {
                value = tab
                    .observed
                    .input(
                        wire,
                        &tab.page,
                        cmd,
                        milliseconds(&self.options, "click_timeout_s"),
                    )
                    .await?;
            }
        }
        if value["ok"] == false {
            if managed_wait {
                self.refresh(wire).await?;
            }
            return Ok(value);
        }
        let current = wire.page(&tab.page).context(PageFailure::Unconfirmed)?;
        if matches!(action, "fill" | "select" | "set_viewport")
            && cmd["document_epoch"] != current.epoch
        {
            anyhow::bail!(PageFailure::Unconfirmed);
        }
        self.refresh(wire).await?;
        if matches!(
            action,
            "new_page" | "navigate" | "read" | "back" | "forward" | "reload"
        ) {
            self.title(wire, id).await?;
        }
        let row = self.row(wire, id)?;
        if action == "read" && row["document_epoch"] != self.items[id].epoch {
            return Ok(stale());
        }
        if url_wait {
            if row["url"] != cmd["expected_url"] || value["value"]["url"] != row["url"] {
                return Ok(stale());
            }
        } else if (action == "wait" || (action == "screenshot" && check_document))
            && row["document_epoch"] != cmd["document_epoch"]
        {
            return Ok(stale());
        }
        if matches!(action, "click" | "keys" | "hover")
            && row["document_epoch"] != cmd["document_epoch"]
        {
            value["input_sent"] = true.into();
            value["navigated"] = true.into();
            value["input_receipt"] = json!({"action":action,"owner_chat_id":self.chat,
                "tab_id":id,"target":cmd["target"],"document_epoch":cmd["document_epoch"]});
        }
        value["ok"] = true.into();
        value["target"] = row.clone();
        value["state"] = row;
        Ok(value)
    }
}
