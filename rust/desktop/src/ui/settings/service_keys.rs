use super::*;
use crate::local_models::hex;
use zeroize::Zeroizing;

mod draw;
#[cfg(test)]
mod tests;

#[cfg(feature = "smoke")]
impl Settings {
    pub(crate) fn service_inventory(&self) -> Option<(bool, bool)> {
        let panel = self.service_keys.as_ref()?;
        let review = panel.review.as_ref()?;
        assert!(review.rows.iter().all(|r| !r.stored));
        if review.access {
            for service in ["web", "models", "browser"] {
                assert!(review.rows.iter().any(|r| r.service == service));
            }
        }
        if let Some(edit) = &panel.edit {
            assert!(!edit.reviewed && !edit.clear && edit.key.is_empty());
            assert_eq!(review.rows[edit.index].provider, "huggingface");
        }
        Some((review.access, panel.edit.is_some()))
    }
}

const SCHEMA: &str = "variant1.service-keys.v1";
const EXPIRED: &str = "Review expired. Refresh to check the current keys.";
const UNCONFIRMED: &str =
    "Couldn’t confirm the key change. Refresh to check before making another change.";
const UNAVAILABLE: &str = "Service keys are unavailable. Refresh to check again.";

const DESTINATIONS: [(&str, &str, &str, &str); 11] = [
    (
        "models",
        "huggingface",
        "Hugging Face",
        "https://huggingface.co",
    ),
    (
        "web",
        "brave-free",
        "Brave Search",
        "https://api.search.brave.com",
    ),
    ("web", "exa", "Exa", "https://api.exa.ai"),
    ("web", "firecrawl", "Firecrawl", "https://api.firecrawl.dev"),
    ("web", "keenable", "Keenable", "https://api.keenable.ai/v1"),
    ("web", "parallel", "Parallel", "https://api.parallel.ai"),
    ("web", "tavily", "Tavily", "https://api.tavily.com"),
    ("web", "xai", "xAI", "https://api.x.ai/v1"),
    (
        "browser",
        "browserbase",
        "Browserbase",
        "https://api.browserbase.com",
    ),
    (
        "browser",
        "browser-use",
        "Browser Use",
        "https://api.browser-use.com",
    ),
    (
        "browser",
        "firecrawl",
        "Firecrawl",
        "https://api.firecrawl.dev",
    ),
];

#[derive(Clone, Copy)]
struct Row {
    service: &'static str,
    provider: &'static str,
    name: &'static str,
    destination: &'static str,
    stored: bool,
    active: bool,
}

impl Row {
    fn matches(&self, msg: &Value) -> bool {
        msg["service"] == self.service
            && msg["provider"] == self.provider
            && msg["destination"] == self.destination
    }
}
struct Review {
    proof: Zeroizing<String>,
    expires: Instant,
    access: bool,
    rows: Vec<Row>,
}
impl Review {
    fn parse(msg: &Value, started: Instant) -> Option<Self> {
        if msg.as_object()?.len() != 10 || msg["expires_in_ms"] != 120000 {
            return None;
        }
        let proof = msg["review_id"].as_str()?;
        let access = msg["access"].as_bool()?;
        let items = msg["items"].as_array()?;
        if !hex(proof, 64) || items.len() > DESTINATIONS.len() || (!access && !items.is_empty()) {
            return None;
        }
        let mut rows = Vec::new();
        let mut active_seen = false;
        for (service, provider, name, destination) in DESTINATIONS {
            let mut row = Row {
                service,
                provider,
                name,
                destination,
                stored: false,
                active: false,
            };
            let Some(item) = items.iter().find(|x| row.matches(x)) else {
                continue;
            };
            row.stored = item["stored"].as_bool()?;
            row.active = item["active"].as_bool()?;
            if item.as_object()?.len() != 5 || (row.active && (service != "web" || active_seen)) {
                return None;
            }
            active_seen |= row.active;
            rows.push(row);
        }
        if rows.len() != items.len() {
            return None;
        }
        Some(Self {
            proof: Zeroizing::new(proof.to_owned()),
            expires: started + Duration::from_secs(120),
            access,
            rows,
        })
    }
}
struct Edit {
    index: usize,
    clear: bool,
    key: Zeroizing<String>,
    reviewed: bool,
}
impl Edit {
    fn ready(&self) -> bool {
        if self.clear {
            self.key.is_empty()
        } else {
            (1..=8192).contains(&self.key.len()) && self.key.bytes().all(|c| c.is_ascii_graphic())
        }
    }
}
enum Action {
    Refresh,
    Edit(usize, bool),
    Review,
    Cancel,
    Confirm,
}
struct Request {
    id: String,
    started: Instant,
    op: &'static str,
    row: Option<Row>,
}
pub(super) struct Panel {
    epoch: u64,
    owner: String,
    filter: String,
    review: Option<Review>,
    pending: Option<Request>,
    edit: Option<Edit>,
    notice: &'static str,
    pub(super) serial: u64,
}
impl Panel {
    pub(super) fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub(super) fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.row.is_some())
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        deck.service_key_review
            && deck.epoch == self.epoch
            && deck.ready()
            && deck.active == self.owner
    }
    pub(super) fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        if !deck.service_key_review || !deck.ready() || deck.active.is_empty() {
            return None;
        }
        let mut panel = Self {
            epoch: deck.epoch,
            owner: deck.active.clone(),
            filter: String::new(),
            review: None,
            edit: None,
            pending: None,
            notice: "",
            serial: 0,
        };
        let read = panel.act(Action::Refresh, now)?;
        Some((panel, read))
    }
    fn close(&mut self, notice: &'static str) {
        self.serial = self.serial.wrapping_add(1);
        self.pending = None;
        self.review = None;
        self.edit = None;
        self.notice = notice;
    }
    pub(super) fn changed(&mut self) {
        if self.review.is_some() || self.pending.as_ref().is_some_and(|p| p.row.is_none()) {
            self.close("Search settings changed. Refresh service keys.")
        }
    }
    fn tick(&mut self, now: Instant) {
        if self.review.as_ref().is_some_and(|r| now >= r.expires) {
            self.close(EXPIRED)
        }
        if let Some(p) = &self.pending
            && now.duration_since(p.started) >= Duration::from_secs(20)
        {
            self.close(if p.row.is_some() {
                UNCONFIRMED
            } else {
                UNAVAILABLE
            });
        }
    }
    fn request(&mut self, op: &'static str, row: Option<Row>, now: Instant) -> Value {
        self.close("");
        let id = Uuid::new_v4().to_string();
        let mut cmd =
            json!({"type":format!("service-keys:{op}"),"request_id":id,"session_id":self.owner});
        if let Some(item) = row {
            cmd["service"] = item.service.into();
            cmd["provider"] = item.provider.into();
            cmd["destination"] = item.destination.into();
            cmd["confirmed"] = true.into();
        }
        self.pending = Some(Request {
            id,
            started: now,
            op,
            row,
        });
        cmd
    }
    fn act(&mut self, action: Action, now: Instant) -> Option<Value> {
        self.tick(now);
        if self.pending.is_some() {
            return None;
        }
        if matches!(action, Action::Refresh) {
            return Some(self.request("get", None, now));
        }
        let review = self.review.as_ref()?;
        if !review.access {
            return None;
        }
        match action {
            Action::Edit(index, clear) if self.edit.is_none() => {
                let row = review.rows.get(index)?;
                if clear && !row.stored {
                    return None;
                }
                self.edit = Some(Edit {
                    index,
                    clear,
                    key: Zeroizing::default(),
                    reviewed: clear,
                });
            }
            Action::Cancel => self.edit = None,
            Action::Review => {
                let edit = self.edit.as_mut()?;
                if edit.reviewed || !edit.ready() {
                    return None;
                }
                edit.reviewed = true;
            }
            Action::Confirm => {
                let edit = self.edit.as_mut()?;
                if !edit.reviewed || !edit.ready() {
                    return None;
                }
                let row = *review.rows.get(edit.index)?;
                if edit.clear && !row.stored {
                    return None;
                }
                let key = (!edit.clear).then(|| std::mem::take(&mut *edit.key));
                let proof = std::mem::take(&mut *self.review.as_mut()?.proof);
                let mut cmd =
                    self.request(if key.is_some() { "set" } else { "clear" }, Some(row), now);
                cmd["review_id"] = Value::String(proof);
                if let Some(input) = key {
                    cmd["key"] = Value::String(input)
                }
                return Some(cmd);
            }
            _ => return None,
        }
        self.serial = self.serial.wrapping_add(1);
        None
    }
    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        let Some(req) = &self.pending else {
            return false;
        };
        if msg["request_id"] != req.id {
            return false;
        }
        self.close(if req.row.is_some() {
            UNCONFIRMED
        } else {
            UNAVAILABLE
        });
        true
    }
    pub(super) fn receive(&mut self, msg: &Value, now: Instant) {
        self.tick(now);
        let Some(req) = &self.pending else { return };
        if msg["request_id"] != req.id || msg["session_id"] != self.owner {
            return;
        }
        if msg["type"] != "service-keys:result"
            || msg["schema"] != SCHEMA
            || msg["operation"] != req.op
            || msg["ok"] != true
        {
            self.failed(msg);
            return;
        }
        if let Some(row) = req.row {
            self.close(
                if msg.as_object().is_some_and(|m| m.len() == 9) && row.matches(msg) {
                    if req.op == "set" {
                        "Service key saved. Refresh to review another key."
                    } else {
                        "Service key cleared. Refresh to review another key."
                    }
                } else {
                    UNCONFIRMED
                },
            );
        } else if let Some(review) = Review::parse(msg, req.started) {
            self.close("");
            self.review = Some(review);
        } else {
            self.close(UNAVAILABLE)
        }
    }
}
