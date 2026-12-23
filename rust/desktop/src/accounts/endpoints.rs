mod form;
#[cfg(test)]
mod tests;
pub(crate) use form::{Draft, Endpoint, PROTOCOL};

use super::{Accounts, CHECK, Stage, keys::valid_key, nonce, wire::Body};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const UNKNOWN: &str =
    "The change is unconfirmed. Check the updated list before making another change.";

#[derive(Deserialize, Default)]
pub(crate) struct Inventory {
    guarded_controls: bool,
    revision: String,
    pub can_store_key: bool,
    pub items: Vec<Endpoint>,
}

impl Inventory {
    fn validate(&self) -> bool {
        let mut seen = HashSet::new();
        self.guarded_controls
            && self.revision.len() == 64
            && self
                .revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.items.len() <= 64
            && self.items.iter().all(|row| seen.insert(&row.id))
    }

    pub fn can_create(&self) -> bool {
        self.guarded_controls && self.items.len() < 64
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Create,
    Edit,
    Remove,
    SetKey,
    ClearKey,
}

impl Action {
    fn code(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Edit => "edit",
            Self::Remove => "remove",
            Self::SetKey => "set_key",
            Self::ClearKey => "clear_key",
        }
    }
}

pub(super) enum Receipt {
    List(Inventory),
    Applied {
        action: String,
        id: String,
        base: String,
    },
    Rejected,
}

impl Receipt {
    pub(super) fn parse(frame: &Value) -> Option<Self> {
        if frame.get("error").is_some() && frame["type"] != "cloud:custom-endpoint:error" {
            return None;
        }
        match (frame["type"].as_str()?, frame["operation"].as_str()?) {
            ("cloud:custom-endpoint:reviewed", "review") => {
                let list = Inventory::deserialize(frame).ok()?;
                list.validate().then_some(Self::List(list))
            }
            ("cloud:custom-endpoint:applied", "apply") => Some(Self::Applied {
                action: frame["action"].as_str()?.into(),
                id: frame["id"].as_str()?.into(),
                base: frame["base_url"].as_str()?.into(),
            }),
            ("cloud:custom-endpoint:error", "apply") => Some(Self::Rejected),
            _ => None,
        }
    }
}

pub(crate) struct Review {
    pub action: Action,
    pub selected: Option<usize>,
    pub draft: Draft,
    pub key: Zeroizing<String>,
    expires: Instant,
}

impl Review {
    pub fn ready(&self, inventory: &Inventory, now: Instant) -> bool {
        if now >= self.expires || self.draft.problem().is_some() {
            return false;
        }
        if self.action == Action::Create {
            return inventory.can_create() && self.selected.is_none();
        }
        let Some(item) = self.selected.and_then(|i| inventory.items.get(i)) else {
            return false;
        };
        if !item.allows(self.action, inventory.can_store_key) {
            return false;
        }
        if self.action == Action::Edit {
            return item.changed(&self.draft);
        }
        self.draft == item.draft()
            && (self.action != Action::SetKey
                || valid_key(&self.key)
                    && !item.id.contains(self.key.as_str())
                    && !item.base_url.contains(self.key.as_str()))
    }
}

pub(crate) enum Page {
    Loading {
        request: String,
        deadline: Instant,
    },
    Unavailable,
    List,
    Form {
        selected: Option<usize>,
        draft: Draft,
    },
    Review(Review),
    Saving {
        request: String,
        deadline: Instant,
        action: Action,
        target: Option<String>,
        base: String,
    },
}

pub(crate) struct Panel {
    pub inventory: Inventory,
    pub page: Page,
    pub notice: Option<&'static str>,
}

impl Panel {
    pub fn load(&mut self, now: Instant, notice: Option<&'static str>) -> Value {
        self.notice = notice;
        self.inventory = Inventory::default();
        let request = nonce();
        let cmd = json!({"type":"cloud:custom-endpoint:review","request_id":request});
        self.page = Page::Loading {
            request,
            deadline: now + CHECK,
        };
        cmd
    }

    pub(super) fn request_id(&self) -> Option<&str> {
        match &self.page {
            Page::Loading { request, .. } | Page::Saving { request, .. } => Some(request),
            _ => None,
        }
    }

    pub fn choose(&mut self, action: Action, selected: Option<usize>, now: Instant) {
        if !matches!(self.page, Page::List) {
            return;
        }
        let draft = match selected {
            Some(i) => {
                let Some(row) = self
                    .inventory
                    .items
                    .get(i)
                    .filter(|r| r.allows(action, self.inventory.can_store_key))
                else {
                    return;
                };
                row.draft()
            }
            None if action == Action::Create && self.inventory.can_create() => Draft::default(),
            None => return,
        };
        self.notice = None;
        self.page = if matches!(action, Action::Create | Action::Edit) {
            Page::Form { selected, draft }
        } else {
            Page::Review(Review {
                action,
                selected,
                draft,
                key: Zeroizing::default(),
                expires: now + Duration::from_secs(120),
            })
        };
    }

    pub fn review_form(&mut self, now: Instant) {
        let Page::Form { selected, draft } = &self.page else {
            return;
        };
        let review = Review {
            action: if selected.is_some() {
                Action::Edit
            } else {
                Action::Create
            },
            selected: *selected,
            draft: draft.clone(),
            key: Zeroizing::default(),
            expires: now + Duration::from_secs(120),
        };
        if review.ready(&self.inventory, now) {
            self.page = Page::Review(review);
        }
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        let Page::Review(review) = &mut self.page else {
            return None;
        };
        if !review.ready(&self.inventory, now) {
            return None;
        }
        let request = nonce();
        let action = review.action;
        let target = review.selected.map(|i| self.inventory.items[i].id.clone());
        let draft = &review.draft;
        let mut cmd = json!({"type":"cloud:custom-endpoint:apply","request_id":request,"action":action.code(),
            "expected_revision":self.inventory.revision,"approved":true});
        if matches!(action, Action::Create | Action::Edit) {
            cmd["endpoint"] = json!({"name":draft.name,"base_url":draft.base,"model":draft.model,"context_length":draft.tokens()?});
            if let Some(id) = &target {
                cmd["endpoint"]["id"] = id.clone().into();
            }
        } else {
            cmd["id"] = target.as_ref()?.clone().into();
            cmd["base_url"] = draft.base.clone().into();
            if action == Action::SetKey {
                cmd["key"] = std::mem::take(&mut *review.key).into();
            }
        }
        self.page = Page::Saving {
            request,
            deadline: now + CHECK,
            action,
            target,
            base: draft.base.clone(),
        };
        Some(cmd)
    }

    pub(super) fn tick(&mut self, now: Instant) -> Option<Value> {
        match &self.page {
            Page::Loading { deadline, .. } if now >= *deadline => self.page = Page::Unavailable,
            Page::Saving { deadline, .. } if now >= *deadline => {
                return Some(self.load(now, Some(UNKNOWN)));
            }
            Page::Review(review) if now >= review.expires => {
                return Some(self.load(now, Some("Review expired. No change was sent.")));
            }
            _ => {}
        }
        None
    }

    pub(super) fn receive(
        &mut self,
        body: Body,
        now: Instant,
        refresh: &mut bool,
    ) -> Option<Value> {
        match &self.page {
            Page::Loading { .. } => {
                if let Body::Endpoints(Receipt::List(list)) = body {
                    self.inventory = list;
                    self.page = Page::List;
                } else {
                    self.page = Page::Unavailable;
                }
            }
            Page::Saving {
                action,
                target,
                base,
                ..
            } => {
                let notice = match body {
                    Body::Endpoints(Receipt::Applied {
                        action: op,
                        id,
                        base: address,
                    }) if action.code() == op
                        && *base == address
                        && form::valid_id(&id)
                        && target.as_ref().map_or_else(
                            || self.inventory.items.iter().all(|item| item.id != id),
                            |known| *known == id,
                        ) =>
                    {
                        *refresh = true;
                        match action {
                            Action::Create => {
                                "Endpoint saved. Add an API key separately if needed."
                            }
                            Action::Edit => "Endpoint updated.",
                            Action::Remove => "Endpoint removed.",
                            Action::SetKey => "API key saved.",
                            Action::ClearKey => "API key removed.",
                        }
                    }
                    Body::Endpoints(Receipt::Rejected) => {
                        "Change declined. Review the latest settings and usage before trying again."
                    }
                    _ => UNKNOWN,
                };
                return Some(self.load(now, Some(notice)));
            }
            _ => {}
        }
        None
    }
}

impl Accounts {
    pub fn open_endpoints(&mut self, now: Instant) -> Option<Value> {
        if !matches!(self.stage, Stage::Ready) {
            return None;
        }
        self.notice = None;
        let mut panel = Panel {
            inventory: Inventory::default(),
            page: Page::Unavailable,
            notice: None,
        };
        let cmd = panel.load(now, None);
        self.stage = Stage::Endpoints(Box::new(panel));
        Some(cmd)
    }
}
