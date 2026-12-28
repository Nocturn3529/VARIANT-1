use super::{
    Body, Draft, Duration, HashSet, Instant, Inventory, Page, Panel, Receipt, Value, form, json,
    nonce,
};

pub(crate) struct Response {
    base: String,
    pub latency_ms: u64,
    pub status: Option<u16>,
    pub models: Vec<String>,
}

impl Response {
    pub(super) fn parse(frame: &Value) -> Option<Self> {
        if !frame.as_object()?.keys().all(|k| {
            matches!(
                k.as_str(),
                "type"
                    | "operation"
                    | "request_id"
                    | "ok"
                    | "reachable"
                    | "base_url"
                    | "models"
                    | "message"
                    | "latency_ms"
                    | "status_code"
            )
        }) {
            return None;
        }
        let status = if frame["ok"].as_bool()? {
            if frame["reachable"] != true || frame.get("status_code").is_some() {
                return None;
            }
            None
        } else {
            let code = u16::try_from(frame["status_code"].as_u64()?).ok()?;
            if !(code == 0 || (100..=599).contains(&code)) || frame["reachable"] != (code != 0) {
                return None;
            }
            Some(code)
        };
        let rows = frame["models"].as_array()?;
        if rows.len() > 500 || (status.is_some() && !rows.is_empty()) {
            return None;
        }
        let mut seen = HashSet::new();
        let mut models = Vec::with_capacity(rows.len());
        for row in rows {
            let model = row.as_str()?;
            if model.chars().take(301).count() > 300 || !form::visible(model) || !seen.insert(model)
            {
                return None;
            }
            models.push(model.to_owned());
        }
        Some(Self {
            base: frame["base_url"].as_str()?.into(),
            latency_ms: frame["latency_ms"].as_u64()?,
            status,
            models,
        })
    }
}

pub(crate) enum State {
    Review(Instant),
    Pending { request: String, deadline: Instant },
    Complete(Response),
    Unavailable,
    Expired,
}

pub(crate) struct Probe {
    pub selected: Option<usize>,
    revision: String,
    pub draft: Draft,
    pub id: String,
    pub keyed: bool,
    pub state: State,
}

impl Probe {
    pub(super) fn request_id(&self) -> Option<&str> {
        if let State::Pending { request, .. } = &self.state {
            Some(request)
        } else {
            None
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        match self.state {
            State::Pending { deadline, .. } if now >= deadline => self.state = State::Unavailable,
            State::Review(until) if now >= until => self.state = State::Expired,
            _ => {}
        }
    }

    pub(super) fn receive(&mut self, body: Body) {
        if self.request_id().is_some() {
            self.state = match body {
                Body::Endpoints(Receipt::Discovered(reply)) if reply.base == self.draft.base => {
                    State::Complete(reply)
                }
                _ => State::Unavailable,
            };
        }
    }

    pub fn confirm(&mut self, inventory: &Inventory, now: Instant) -> Option<Value> {
        self.tick(now);
        let State::Review(_) = self.state else {
            return None;
        };
        let current = self.selected.and_then(|i| inventory.items.get(i));
        if inventory.revision != self.revision
            || if self.selected.is_none() {
                !inventory.endpoint_options || !self.draft.can_test() || self.keyed
            } else {
                !current.is_some_and(|item| {
                    item.can_discover(inventory.can_store_key)
                        && item.id == self.id
                        && item.draft() == self.draft
                        && (item.credential_count == 1) == self.keyed
                })
            }
        {
            self.state = State::Expired;
            return None;
        }
        let request = nonce();
        let mut command = json!({"type":"cloud:custom-endpoint:validate","request_id":request,
            "approved":true,"expected_revision":self.revision,
            "endpoint":{"id":self.id,"base_url":self.draft.base,"name":self.draft.name,
                "model":self.draft.model,"discover_models":true}});
        if self.selected.is_none() {
            command["draft"] = true.into();
            command["endpoint"] =
                json!({"name":self.draft.name, "base_url":self.draft.base, "discover_models":true});
        }
        self.state = State::Pending {
            request,
            deadline: now + Duration::from_secs(30),
        };
        Some(command)
    }
}

impl Panel {
    pub fn test_draft(&mut self, now: Instant) {
        let Page::Form {
            selected: None,
            draft,
        } = &self.page
        else {
            return;
        };
        if !self.inventory.endpoint_options || !draft.can_test() {
            return;
        }
        self.page = Page::Discovery(Probe {
            selected: None,
            revision: self.inventory.revision.clone(),
            id: "Unsaved endpoint".into(),
            draft: draft.clone(),
            keyed: false,
            state: State::Review(now + Duration::from_secs(60)),
        });
    }

    pub fn review_discovery(&mut self, selected: usize, now: Instant) {
        if !matches!(self.page, Page::List) {
            return;
        }
        let Some(item) = self
            .inventory
            .items
            .get(selected)
            .filter(|row| row.can_discover(self.inventory.can_store_key))
        else {
            return;
        };
        self.notice = None;
        self.page = Page::Discovery(Probe {
            selected: Some(selected),
            revision: self.inventory.revision.clone(),
            id: item.id.clone(),
            draft: item.draft(),
            keyed: item.credential_count == 1,
            state: State::Review(now + Duration::from_secs(60)),
        });
    }
}
