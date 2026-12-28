use crate::local_models::{path, text};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[cfg(test)]
pub(crate) mod tests;

const TARGET: &str = "managed-binary:llamacpp";
const RUNTIME: &str = "llamacpp";
const UNKNOWN: &str = "Engine status is unconfirmed. Refresh before making another change.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Repair,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Update => "Update",
            Self::Repair => "Repair",
        }
    }
}

#[derive(PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    pub tag: String,
    pub backend: String,
}

pub struct Job {
    pub id: String,
    pub status: String,
    pub outcome_unconfirmed: bool,
    pub progress: u64,
    pub step: String,
    pub output: String,
    pub bytes: Option<(u64, u64)>,
}

impl Job {
    fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?;
        let status = row["status"].as_str()?;
        if row["runtime_id"] != RUNTIME
            || row["target_id"] != TARGET
            || !text(id, 200)
            || id.trim() != id
            || !matches!(
                status,
                "queued" | "leased" | "running" | "waiting" | "error" | "done" | "cancelled"
            )
        {
            return None;
        }
        let step = row["step"]
            .as_str()
            .filter(|s| text(s, 160))
            .unwrap_or(status);
        let mut logs: Vec<&str> = row["logs"]
            .as_array()
            .into_iter()
            .flatten()
            .take(26)
            .filter_map(Value::as_str)
            .filter(|s| {
                matches!(
                    *s,
                    "Checking llama.cpp release"
                        | "Downloading llama.cpp"
                        | "Unpacking runtime"
                        | "Verifying llama-server"
                        | "Publishing runtime"
                        | "Activating runtime"
                        | "Installed"
                )
            })
            .collect();
        logs.push(if row["outcome_unconfirmed"] == true {
            "Installation unconfirmed"
        } else {
            status
        });
        Some(Self {
            output: logs.join("\n"),
            id: id.into(),
            status: status.into(),
            outcome_unconfirmed: status == "error" && row["outcome_unconfirmed"] == true,
            step: step.into(),
            progress: row["progress"].as_u64().unwrap_or_default().min(100),
            bytes: row["done_bytes"]
                .as_u64()
                .zip(row["total_bytes"].as_u64())
                .filter(|(done, total)| *total > 0 && done <= total),
        })
    }

    pub fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "queued" | "leased" | "running" | "waiting"
        )
    }
}

pub struct Platform {
    pub tag: String,
    pub backends: Vec<String>,
    pub recommended: String,
    pub running: bool,
    pub custom: bool,
    pub installed: bool,
    pub selected: String,
    pub job: Option<Job>,
    action: Option<Action>,
}

impl Platform {
    fn parse(frame: &Value) -> Option<Self> {
        let local = &frame["local_runtime"];
        let tag = local["tag"].as_str()?;
        let build = tag.strip_prefix('b')?;
        if build.is_empty() || build.len() > 16 || !build.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut targets = frame["targets"]
            .as_array()?
            .iter()
            .filter(|row| row["id"] == TARGET);
        let target = targets.next()?;
        let mut backends = vec![];
        let recommended = local["recommended_backend"].as_str().unwrap_or_default();
        for name in local["available_backends"].as_array().into_iter().flatten() {
            let name = name.as_str()?;
            if !matches!(name, "metal" | "cuda" | "cpu" | "vulkan")
                || backends.iter().any(|b| b == name)
            {
                return None;
            }
            backends.push(name.to_owned());
        }
        let installed = local["managed_installed"].as_bool()?;
        let update = local["update_available"].as_bool()?;
        let selected = local["active_binary"].as_str()?;
        if !selected.is_empty() && !path(selected) {
            return None;
        }
        let enabled = local["native_install"] == true
            && local["supported"] == true
            && target["manageable"] == true
            && target["runtime_id"] == RUNTIME
            && target["kind"] == "managed_binary"
            && target["tag"] == tag
            && target["installed"] == installed
            && targets.next().is_none()
            && backends.iter().any(|name| name == recommended);
        let action = enabled.then_some(if update {
            Action::Update
        } else if installed {
            Action::Repair
        } else {
            Action::Install
        });
        let mut job: Option<Job> = None;
        for row in frame["install_jobs"]
            .as_array()?
            .iter()
            .filter(|row| row["target_id"] == TARGET)
        {
            let next = Job::parse(row)?;
            if next.active() && job.as_ref().is_some_and(Job::active) {
                return None;
            }
            if job.is_none() || next.active() {
                job = Some(next);
            }
        }
        Some(Self {
            tag: tag.into(),
            backends,
            recommended: recommended.into(),
            action,
            job,
            running: local["engine_ready"].as_bool()?,
            custom: local["custom_active"].as_bool()?,
            selected: selected.into(),
            installed,
        })
    }

    pub fn active(&self) -> Option<&Job> {
        self.job.as_ref().filter(|j| j.active())
    }

    pub fn action(&self) -> Option<Action> {
        self.action.filter(|_| self.active().is_none())
    }
}

enum Request {
    Check,
    Start(Plan),
    Cancel(String),
}

struct Pending {
    id: String,
    deadline: Instant,
    request: Request,
}

#[derive(Default)]
pub struct Panel {
    pub data: Option<Platform>,
    pub backend: String,
    pub notice: Option<&'static str>,
    pending: Option<Pending>,
    review: Option<(Plan, Instant)>,
    cancelled: Option<String>,
    poll: Option<Instant>,
}

impl Panel {
    pub fn changing(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| !matches!(p.request, Request::Check))
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn review(&self) -> Option<&Plan> {
        self.review.as_ref().map(|(plan, _)| plan)
    }

    fn issue(&mut self, request: Request, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        let cmd = match &request {
            Request::Check => json!({"type":"inference:platform:get","request_id":id}),
            Request::Start(plan) => json!({"type":"inference:install","request_id":id,
                "runtime_id":RUNTIME,"target_id":TARGET,"backend":plan.backend,
                "operation":plan.action.name().to_ascii_lowercase()}),
            Request::Cancel(job) => {
                json!({"type":"inference:install:cancel","request_id":id,"id":job})
            }
        };
        self.pending = Some(Pending {
            id,
            request,
            deadline: now + Duration::from_secs(15),
        });
        self.poll = None;
        cmd
    }

    pub fn refresh(&mut self, now: Instant) -> Option<Value> {
        if self.waiting() || self.review.is_some() {
            return None;
        }
        self.notice = None;
        Some(self.issue(Request::Check, now))
    }

    fn plan(&self) -> Option<Plan> {
        let data = self.data.as_ref()?;
        if self.waiting() || !data.backends.contains(&self.backend) {
            return None;
        }
        Some(Plan {
            action: data.action()?,
            backend: self.backend.clone(),
            tag: data.tag.clone(),
        })
    }

    pub fn choose(&mut self, now: Instant) {
        if self.review.is_none()
            && let Some(plan) = self.plan()
        {
            self.review = Some((plan, now + Duration::from_secs(60)));
        }
    }

    pub fn back(&mut self) {
        self.review = None;
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        let (plan, expiry) = self.review.take()?;
        if now >= expiry || self.plan().as_ref() != Some(&plan) {
            self.uncertain();
            return None;
        }
        Some(self.issue(Request::Start(plan), now))
    }

    pub fn can_cancel(&self) -> bool {
        !self.waiting()
            && self.review.is_none()
            && self.data.as_ref().is_some_and(|d| {
                d.action.is_some()
                    && d.active()
                        .is_some_and(|job| self.cancelled.as_ref() != Some(&job.id))
            })
    }

    pub fn cancel(&mut self, id: &str, now: Instant) -> Option<Value> {
        if !self.can_cancel() || self.data.as_ref()?.active()?.id != id {
            return None;
        }
        Some(self.issue(Request::Cancel(id.into()), now))
    }

    fn uncertain(&mut self) {
        *self = Self {
            notice: Some(UNKNOWN),
            ..Self::default()
        };
    }

    pub fn tick(&mut self, now: Instant) -> Option<Value> {
        if self.pending.as_ref().is_some_and(|p| now >= p.deadline)
            || self.review.as_ref().is_some_and(|(_, at)| now >= *at)
        {
            self.uncertain();
        }
        if self.poll.is_some_and(|at| now >= at) {
            return self.refresh(now);
        }
        None
    }

    pub fn failed(&mut self, frame: &Value) -> bool {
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

    pub fn receive(&mut self, frame: &Value, now: Instant) {
        if self.pending.as_ref().is_some_and(|p| now >= p.deadline) {
            self.uncertain();
            return;
        }
        if self.review.is_some()
            && frame.get("request_id").is_none()
            && (frame["type"] == "inference:platform"
                || frame["type"] == "inference:install:job" && frame["target_id"] == TARGET)
        {
            return self.uncertain();
        }
        if let Some(pending) = &self.pending {
            if frame["request_id"] != pending.id {
                return;
            }
            let pending = self.pending.take().unwrap();
            match pending.request {
                Request::Check if frame["type"] == "inference:platform" => {
                    let Some(data) = Platform::parse(frame) else {
                        return self.uncertain();
                    };
                    if !data.backends.contains(&self.backend) {
                        self.backend.clone_from(&data.recommended);
                    }
                    if data.active().map(|j| &j.id) != self.cancelled.as_ref() {
                        self.cancelled = None;
                    }
                    self.poll = data.active().map(|_| now + Duration::from_secs(3));
                    self.data = Some(data);
                    return;
                }
                Request::Start(plan)
                    if frame["type"] == "inference:install:job"
                        && frame["tag"] == plan.tag
                        && frame["backend"] == plan.backend
                        && frame["operation"] == plan.action.name().to_ascii_lowercase() => {}
                Request::Cancel(job)
                    if frame["type"] == "inference:install:cancelled"
                        && frame["cancelled"].is_boolean() =>
                {
                    if frame["cancelled"] == true {
                        self.cancelled = Some(job);
                    }
                    self.poll = Some(now);
                    return;
                }
                _ => return self.uncertain(),
            }
        } else if frame["type"] != "inference:install:job"
            || frame.get("request_id").is_some()
            || !self
                .data
                .as_ref()
                .and_then(Platform::active)
                .is_some_and(|j| frame["id"] == j.id)
        {
            return;
        }
        let Some(job) = Job::parse(frame) else {
            return self.uncertain();
        };
        self.poll = Some(if job.active() {
            now + Duration::from_secs(3)
        } else {
            now
        });
        if let Some(data) = &mut self.data {
            data.job = Some(job);
        }
    }
}
