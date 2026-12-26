pub(crate) mod capabilities;
pub(crate) mod hub;
pub(crate) mod prewarm;

use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(|c| {
            c.is_control() || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
        })
}

pub(crate) fn path(s: &str) -> bool {
    text(s, 4096)
        && Path::new(s).is_absolute()
        && !Path::new(s)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

pub(crate) fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) struct Model {
    id: String,
    pub label: String,
    pub path: String,
    pub projector: String,
    pub bytes: u64,
    pub downloaded: bool,
    identity: Option<String>,
}

impl Model {
    pub(crate) fn verified(&self) -> bool {
        self.identity.is_some()
    }

    fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?;
        let label = row["name"].as_str()?;
        let model = row["path"].as_str()?;
        let projector = row["mmproj"].as_str()?;
        if !hex(id.strip_prefix("local_")?, 24)
            || !text(label, 512)
            || !path(model)
            || !(projector.is_empty() || path(projector))
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            label: label.into(),
            path: model.into(),
            projector: projector.into(),
            bytes: row["size_bytes"].as_u64()?,
            downloaded: row["managed_download"] == true,
            identity: row["file_identity"]
                .as_str()
                .filter(|s| hex(s, 64))
                .map(str::to_owned),
        })
    }
}

pub(crate) struct Inventory {
    pub models: Vec<Model>,
    pub current: String,
    pub ready: bool,
    pub managed: bool,
    pub switching: bool,
    pub warning: bool,
    pub read_only: bool,
    pub memory: Option<(u64, u64)>,
    pub(crate) instance: String,
    activate: bool,
    eject: bool,
}

impl Inventory {
    pub(crate) fn parse(data: &Value) -> Option<Self> {
        let runtime = &data["runtime"];
        let managed = runtime["managed"].as_bool()?;
        let ready = runtime["ready"].as_bool()?;
        let switching = runtime["switching"].as_bool()?;
        let current = runtime["model"].as_str()?;
        if (!current.is_empty() || ready) && !path(current) {
            return None;
        }
        let instance = runtime["instance_id"].as_str().unwrap_or_default();
        let confirmed = if ready {
            hex(instance, 64) && runtime["pid"].as_u64().is_some_and(|p| p > 0)
        } else {
            runtime.get("pid").is_some_and(Value::is_null)
                && (runtime["instance_id"].is_null() || runtime["instance_id"] == "")
        };
        let supports = |name: &str| {
            data["supported_actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|a| a == name))
        };
        let mut models = Vec::new();
        let mut paths = HashSet::new();
        let mut ids = HashSet::new();
        let mut verified = confirmed && data["guarded_controls"] == true;
        for row in data["installed"].as_array()? {
            let Some(model) = Model::parse(row) else {
                verified = false;
                continue;
            };
            if !paths.insert(model.path.clone()) || !ids.insert(model.id.clone()) {
                verified = false;
                continue;
            }
            if row["active"] != (ready && model.path == current) {
                verified = false;
            }
            models.push(model);
        }
        let hardware = &data["hardware"];
        let memory = hardware["ram_available_mb"]
            .as_u64()
            .zip(hardware["ram_total_mb"].as_u64())
            .filter(|(free, total)| *total > 0 && free <= total);
        let read_only = !verified || !managed || switching;
        Some(Self {
            models,
            current: current.into(),
            ready,
            managed,
            switching,
            warning: data["warning"].as_str().is_some_and(|w| !w.is_empty()),
            read_only,
            memory,
            instance: instance.into(),
            activate: !read_only && supports("activate"),
            eject: !read_only && ready && supports("eject"),
        })
    }

    pub fn allowed(&self, action: Action) -> bool {
        match action {
            Action::Load(index) => {
                self.activate
                    && self
                        .models
                        .get(index)
                        .is_some_and(|m| m.verified() && (!self.ready || m.path != self.current))
            }
            Action::Eject => self.eject,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Load(usize),
    Eject,
}

impl Action {
    fn operation(self) -> &'static str {
        match self {
            Self::Load(_) => "activate",
            Self::Eject => "eject",
        }
    }
}

struct Pending {
    id: String,
    action: Option<Action>,
    target: Option<String>,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct Library {
    pub capabilities: Option<capabilities::Snapshot>,
    pub startup_supported: bool,
    pub startup: Option<Box<prewarm::State>>,
    pub hub: Option<Box<hub::Panel>>,
    pub viewer: String,
    pub downloads: bool,
    pub engine: Option<crate::engine::Panel>,
    pub data: Option<Inventory>,
    pub notice: Option<&'static str>,
    pub query: String,
    pending: Option<Pending>,
    confirmation: Option<(Action, Instant)>,
}

impl Library {
    pub fn changing(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.action.is_some())
            || matches!(
                self.startup.as_deref(),
                Some(prewarm::State::Saving { approved: true, .. })
            )
            || self.hub.as_ref().is_some_and(|h| h.busy())
            || self.engine.as_ref().is_some_and(|e| {
                e.changing() || e.data.as_ref().is_some_and(|data| data.active().is_some())
            })
    }

    pub fn busy(&self) -> bool {
        self.startup.is_some()
            || self.pending.is_some()
            || self.hub.as_ref().is_some_and(|h| h.busy())
    }

    pub fn review(&self) -> Option<Action> {
        self.confirmation.map(|(a, _)| a)
    }

    pub fn choose(&mut self, action: Action, now: Instant) {
        if !self.busy()
            && self.hub.as_ref().is_none_or(|h| {
                h.page == hub::Page::Installed && !h.blocked && h.reviewing().is_none()
            })
            && self.confirmation.is_none()
            && self.data.as_ref().is_some_and(|data| data.allowed(action))
        {
            self.confirmation = Some((action, now + Duration::from_secs(120)));
            self.notice = None;
        }
    }

    pub fn cancel(&mut self) {
        self.confirmation = None;
    }

    pub fn refresh(&mut self, now: Instant) -> Option<Value> {
        if self.busy()
            || self.review().is_some()
            || self.hub.as_ref().is_some_and(|h| h.reviewing().is_some())
        {
            return None;
        }
        self.capabilities = None;
        self.hub = None;
        self.notice = None;
        self.data = None;
        let id = Uuid::new_v4().to_string();
        let cmd = json!({"type":"local-models:get","request_id":id});
        self.pending = Some(Pending {
            id,
            action: None,
            target: None,
            deadline: now + Duration::from_secs(15),
        });
        Some(cmd)
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        self.tick(now);
        let (action, _) = self.confirmation.take()?;
        let data = self.data.as_ref()?;
        if self.busy() || !data.allowed(action) {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let mut cmd = json!({"type":format!("local-models:{}",action.operation()),"request_id":id,"expected_instance":data.instance});
        if let Action::Load(index) = action {
            let model = data.models.get(index)?;
            cmd["model_id"] = json!(model.id);
            cmd["expected_current_model"] = json!(data.current);
            cmd["expected_file_identity"] = json!(model.identity.as_ref()?);
        }
        self.pending = Some(Pending {
            id,
            action: Some(action),
            target: cmd["model_id"].as_str().map(str::to_owned),
            deadline: now + Duration::from_secs(120),
        });
        self.capabilities = None;
        self.hub = None;
        self.data = None;
        Some(cmd)
    }

    pub fn tick(&mut self, now: Instant) {
        if self.pending.as_ref().is_some_and(|p| now >= p.deadline)
            || self.confirmation.is_some_and(|(_, end)| now >= end)
        {
            self.uncertain();
        }
    }

    fn uncertain(&mut self) {
        self.capabilities = None;
        self.hub = None;
        self.pending = None;
        self.confirmation = None;
        self.data = None;
        self.notice =
            Some("Local model status is unconfirmed. Refresh before making another change.");
    }

    pub fn failed(&mut self, frame: &Value) -> bool {
        if self.capabilities.as_mut().is_some_and(|s| s.failed(frame)) {
            return true;
        }
        if let Some(startup) = self.startup.as_mut() {
            return startup.failed(frame);
        }
        if let Some(engine) = &mut self.engine {
            return engine.failed(frame);
        }
        if self.hub.as_mut().is_some_and(|h| h.failed(frame)) {
            return true;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| frame["request_id"] == p.id)
        {
            self.uncertain();
            return true;
        }
        false
    }

    pub fn receive(&mut self, frame: &Value, now: Instant) -> Option<Value> {
        if let Some(startup) = self.startup.as_mut() {
            if frame["type"] == "local-models:result" && frame["ok"] == true {
                startup.changed();
            }
            return None;
        }
        self.tick(now);
        if let Some(panel) = self.hub.as_mut().filter(|p| p.busy()) {
            panel.receive(frame, now);
            return None;
        }
        let pending = self.pending.as_ref()?;
        if frame["request_id"] != pending.id
            || frame["type"] != "local-models:result"
            || frame["operation"] != pending.action.map_or("get", Action::operation)
        {
            return None;
        }
        let pending = self.pending.take()?;
        let result = &frame["result"];
        if let Some(change) = pending.action {
            let accepted = frame["ok"] == true
                && match change {
                    Action::Load(_) => {
                        result["status"] == "switched"
                            && result["id"].as_str() == pending.target.as_deref()
                    }
                    Action::Eject => result["status"] == "ejected",
                };
            let refresh = self.refresh(now);
            self.notice = Some(if !accepted {
                "The host couldn’t confirm this change. Check the latest status."
            } else {
                "Updated the local runtime. Chats keep their model choices."
            });
            return refresh;
        }
        if frame["ok"] == true {
            self.data = Inventory::parse(result);
            if self
                .data
                .as_ref()
                .is_some_and(|d| !d.warning && !d.switching)
                && let Some(mut hub) = hub::Panel::parse(result)
            {
                if self.downloads {
                    hub.navigate(hub::Page::Downloads);
                }
                self.hub = Some(Box::new(hub));
            }
        }
        self.downloads = false;
        if self.data.is_none() {
            self.uncertain();
        }
        None
    }
}

#[cfg(test)]
mod tests;
