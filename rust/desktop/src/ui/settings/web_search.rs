use super::*;
use serde::Deserialize;
use std::time::Duration;

mod display;
mod endpoint;
mod searxng;
#[cfg(test)]
mod tests;

const SCHEMA: &str = "variant1.search-choices.v1";
const PROVIDERS: [(&str, &str); 11] = [
    ("disabled", "Disabled"),
    ("variant1", "VARIANT-1"),
    ("ddgs", "DuckDuckGo"),
    ("searxng", "SearXNG"),
    ("brave-free", "Brave Search"),
    ("exa", "Exa"),
    ("firecrawl", "Firecrawl"),
    ("keenable", "Keenable"),
    ("parallel", "Parallel"),
    ("tavily", "Tavily"),
    ("xai", "xAI"),
];
const STALE: &str = "Search settings changed or expired. Refresh to review the current providers.";
const UNCONFIRMED: &str =
    "The host couldn’t confirm the search settings. Refresh to check the current provider.";

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Access {
    Anonymous,
    Saved,
    Unavailable,
    Disabled,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    provider: String,
    access: Access,
    origins: Vec<String>,
    managed: bool,
    autostart: bool,
}

fn origin(text: &str) -> bool {
    text.len() <= 512
        && text.is_ascii()
        && url::Url::parse(text).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https") && u.origin().ascii_serialization() == text
        })
}

impl Choice {
    fn valid(&self) -> bool {
        if (self.managed || self.autostart) && self.provider != "searxng"
            || self.autostart && !self.managed
            || (self.provider == "disabled") != (self.access == Access::Disabled)
        {
            return false;
        }
        match self.access {
            Access::Disabled | Access::Unavailable => {
                self.origins.is_empty() && !self.managed && !self.autostart
            }
            Access::Anonymous | Access::Saved => {
                (1..=2).contains(&self.origins.len()) && self.origins.iter().all(|s| origin(s))
            }
        }
    }
}

struct List {
    endpoint: Option<endpoint::Endpoint>,
    running: bool,
    proof: String,
    rows: Vec<Choice>,
    expires: Instant,
}

impl List {
    fn parse(msg: &Value, sent: Instant, now: Instant) -> Option<(Self, usize)> {
        let proof = msg["review_id"].as_str()?;
        let active = msg["provider"].as_str()?;
        if !crate::local_models::hex(proof, 64)
            || msg["expires_in_ms"] != 120_000
            || msg["choices"].as_array()?.len() != PROVIDERS.len()
        {
            return None;
        }
        let expires = sent + Duration::from_secs(120);
        let mut rows = Vec::<Choice>::deserialize(&msg["choices"]).ok()?;
        let index = |name: &str| PROVIDERS.iter().position(|&(id, _)| id == name);
        rows.sort_by_key(|c| index(&c.provider));
        if now >= expires
            || !rows
                .iter()
                .zip(PROVIDERS)
                .all(|(c, (name, _))| c.provider == name && c.valid())
        {
            return None;
        }
        Some((
            Self {
                endpoint: endpoint::Endpoint::parse(&msg["searxng_config"], &rows),
                running: msg["searxng_running"] == true,
                proof: proof.into(),
                rows,
                expires,
            },
            index(active)?,
        ))
    }
}

struct Pending {
    endpoint: Option<endpoint::Endpoint>,
    sent: Instant,
    id: String,
    selection: Option<(usize, String)>,
}

pub(super) struct Panel {
    epoch: u64,
    viewer: String,
    service_available: bool,
    service: Option<Box<searxng::Service>>,
    editor: Option<endpoint::Editor>,
    active: Option<usize>,
    list: Option<List>,
    chosen: Option<usize>,
    pending: Option<Pending>,
    notice: Option<&'static str>,
    pub(super) serial: u64,
}

impl Panel {
    pub(super) fn show_keys_link(&self) -> bool {
        self.list.is_some()
            && self.chosen.is_none()
            && self.editor.is_none()
            && self.service.is_none()
    }

    pub(super) fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.selection.is_some())
            || self.service.as_ref().is_some_and(|s| s.saving())
    }

    pub(super) fn background(&mut self, now: Instant) -> Option<&'static str> {
        if let Some(service) = self.service.as_mut() {
            return service.background(now);
        }
        self.tick(now);
        (!self.saving()).then_some(self.notice.unwrap_or(UNCONFIRMED))
    }

    pub(super) fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        if !Page::WebSearch.enabled(deck) {
            return None;
        }
        let mut panel = Self {
            epoch: deck.epoch,
            viewer: deck.active.clone(),
            service_available: deck.searxng_review,
            service: None,
            editor: None,
            active: None,
            list: None,
            chosen: None,
            pending: None,
            notice: None,
            serial: 0,
        };
        let read = panel.refresh(now)?;
        Some((panel, read))
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        Page::WebSearch.enabled(deck)
            && self.epoch == deck.epoch
            && self.viewer == deck.active
            && self.service_available == deck.searxng_review
    }

    fn invalidate(&mut self, notice: &'static str) {
        self.editor = None;
        self.service = None;
        self.pending = None;
        self.chosen = None;
        self.active = None;
        self.list = None;
        self.notice = Some(notice);
        self.serial += 1;
    }

    fn begin(&mut self, now: Instant, selection: Option<(usize, String)>) -> String {
        self.editor = None;
        let id = Uuid::new_v4().to_string();
        self.pending = Some(Pending {
            endpoint: None,
            sent: now,
            id: id.clone(),
            selection,
        });
        self.notice = None;
        self.active = None;
        self.chosen = None;
        self.list = None;
        self.serial += 1;
        id
    }

    fn refresh(&mut self, now: Instant) -> Option<Value> {
        if self.service.is_some() || self.pending.is_some() || self.chosen.is_some() {
            return None;
        }
        Some(json!({"type":"web_search:choices:get","request_id":self.begin(now,None)}))
    }

    fn tick(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.sent) >= Duration::from_secs(20))
        {
            self.invalidate(UNCONFIRMED);
        } else if self.list.as_ref().is_some_and(|l| now >= l.expires) {
            self.invalidate(STALE);
        }
    }

    fn available(&self, index: usize) -> bool {
        self.active.is_some_and(|a| a != index)
            && self
                .list
                .as_ref()
                .and_then(|list| list.rows.get(index))
                .is_some_and(|row| row.access != Access::Unavailable)
    }

    fn review(&mut self, index: usize, now: Instant) {
        self.tick(now);
        if self.chosen.is_none() && self.available(index) {
            self.chosen = Some(index);
            self.serial += 1;
        }
    }

    fn decide(&mut self, confirmed: bool, now: Instant) -> Option<Value> {
        self.tick(now);
        let index = self.chosen.take()?;
        self.serial += 1;
        if !confirmed || !self.available(index) {
            return None;
        }
        let proof = self.list.as_ref()?.proof.clone();
        let id = self.begin(now, Some((index, proof.clone())));
        Some(
            json!({"type":"web_search:choices:select","request_id":id,"provider":PROVIDERS[index].0,"confirmed":true,"review_id":proof}),
        )
    }

    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if let Some(service) = &mut self.service {
            return service.failed(msg);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
        {
            self.invalidate(UNCONFIRMED);
            return true;
        }
        false
    }

    pub(super) fn receive(&mut self, msg: &Value, now: Instant) {
        if let Some(service) = &mut self.service {
            if service.receive(msg, now) {
                self.serial += 1;
            }
            return;
        }
        self.tick(now);
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
        {
            return;
        }
        let Some(p) = self.pending.take() else {
            return;
        };
        self.serial += 1;
        if msg["type"] == "web_search:choices" && msg["schema"] == SCHEMA && msg["ok"] == true {
            if let Some((index, proof)) = p.selection {
                if msg["operation"] == "select"
                    && msg["review_id"] == proof
                    && msg["provider"] == PROVIDERS[index].0
                    && msg["searxng"] == json!(p.endpoint)
                {
                    self.active = Some(index);
                    self.notice = Some("Search settings saved. Refresh to review another change.");
                    return;
                }
            } else if msg["operation"] == "get"
                && let Some((list, active)) = List::parse(msg, p.sent, now)
            {
                self.active = Some(active);
                self.list = Some(list);
                return;
            }
        }
        self.invalidate(UNCONFIRMED);
    }
}

impl Settings {
    #[cfg(feature = "smoke")]
    pub(crate) fn search_selection(&self) -> Option<(&'static str, bool)> {
        let panel = self.search.as_ref()?;
        Some((PROVIDERS[panel.active?].0, panel.list.is_some()))
    }

    pub(in crate::ui) fn search_changed(&mut self) {
        if let Some(panel) = &mut self.search {
            panel.invalidate(STALE);
        }
    }
}
