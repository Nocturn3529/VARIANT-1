use super::*;
use zeroize::Zeroizing;

mod display;
#[cfg(test)]
mod tests;

const UNKNOWN: &str =
    "The service response couldn’t be verified. Refresh the saved status before another action.";
const EXPIRED: &str = "This review expired. Refresh the saved status.";
const RETURN: &str = "Refresh to review the current search providers.";

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Check,
    Start,
    Stop,
}

impl Action {
    fn id(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
    fn command(self) -> &'static str {
        match self {
            Self::Check => "searxng:status",
            Self::Start => "searxng:start",
            Self::Stop => "searxng:stop",
        }
    }
}

#[derive(Deserialize)]
struct Status {
    base_url: String,
    ready: bool,
    owned: bool,
    running: bool,
    managed: bool,
    autostart: bool,
    docker_available: bool,
    runtime: String,
    container_name: String,
    docker_image: String,
    allowed_actions: Vec<Action>,
}

impl Status {
    fn local(&self) -> bool {
        origin(&self.base_url)
            && url::Url::parse(&self.base_url).is_ok_and(|url| {
                url.scheme() == "http"
                    && url.port() != Some(0)
                    && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            })
    }

    fn permits(&self, action: Action) -> bool {
        self.local()
            && self.allowed_actions.contains(&action)
            && match action {
                Action::Check => true,
                Action::Start => {
                    self.managed
                        && self.docker_available
                        && !self.ready
                        && !self.running
                        && !self.owned
                }
                Action::Stop => self.managed && self.owned && self.running && self.docker_available,
            }
    }

    fn parse(msg: &Value) -> Option<Self> {
        if msg["allowed_actions"].as_array()?.len() > 3 {
            return None;
        }
        let state = Self::deserialize(msg).ok()?;
        let url = url::Url::parse(&state.base_url).ok()?;
        if state.base_url.len() > 2048
            || !state.base_url.is_ascii()
            || !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.port() == Some(0)
            || url.as_str().trim_end_matches('/') != state.base_url
            || !matches!(state.runtime.as_str(), "" | "docker" | "podman")
            || state.docker_available == state.runtime.is_empty()
            || state.container_name.len() > 128
            || !state
                .container_name
                .as_bytes()
                .first()?
                .is_ascii_alphanumeric()
            || !state
                .container_name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            || !(1..=384).contains(&state.docker_image.len())
            || !state
                .docker_image
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._:/@-".contains(&c))
            || state
                .allowed_actions
                .iter()
                .enumerate()
                .any(|(i, a)| state.allowed_actions[..i].contains(a) || !state.permits(*a))
        {
            return None;
        }
        Some(state)
    }

    fn same_service(&self, next: &Self) -> bool {
        self.base_url == next.base_url
            && self.container_name == next.container_name
            && self.docker_image == next.docker_image
            && self.managed == next.managed
            && self.autostart == next.autostart
    }
}

struct Review {
    action: Action,
    id: Zeroizing<String>,
    expires: Instant,
}

enum Request {
    Snapshot,
    Review(Action),
    Decision(Review, bool),
}

struct Pending {
    request: Request,
    id: String,
    sent: Instant,
    timeout: Duration,
}

#[derive(Default)]
pub(super) struct Service {
    status: Option<Status>,
    pending: Option<Pending>,
    review: Option<Review>,
    notice: Option<&'static str>,
}

impl Panel {
    pub(super) fn open_service(&mut self, now: Instant) -> Option<Value> {
        if !self.service_available
            || self.pending.is_some()
            || self.chosen.is_some()
            || self.service.is_some()
        {
            return None;
        }
        self.invalidate(RETURN);
        let mut service = Box::<Service>::default();
        let cmd = service.snapshot(now)?;
        self.service = Some(service);
        Some(cmd)
    }
}

impl Service {
    pub(super) fn saving(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| matches!(p.request, Request::Decision(_, true)))
    }

    pub(super) fn background(&mut self, now: Instant) -> Option<&'static str> {
        self.tick(now);
        (!self.saving()).then_some(self.notice.unwrap_or(UNKNOWN))
    }

    fn send(&mut self, request: Request, mut msg: Value, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        msg["request_id"] = json!(id);
        let timeout = Duration::from_secs(if matches!(request, Request::Decision(..)) {
            240
        } else {
            20
        });
        self.pending = Some(Pending {
            request,
            id,
            sent: now,
            timeout,
        });
        self.notice = None;
        msg
    }

    fn snapshot(&mut self, now: Instant) -> Option<Value> {
        if self.pending.is_some() || self.review.is_some() {
            return None;
        }
        self.status = None;
        Some(self.send(
            Request::Snapshot,
            json!({"type":"searxng:status","passive":true}),
            now,
        ))
    }

    fn inspect(&mut self, action: Action, now: Instant) -> Option<Value> {
        let state = self.status.as_ref()?;
        if !state.permits(action)
            || self.notice.is_some()
            || self.review.is_some()
            || self.pending.is_some()
        {
            return None;
        }
        let msg = json!({"type":"searxng:status","review":action.id(),"expected_base_url":state.base_url});
        Some(self.send(Request::Review(action), msg, now))
    }

    fn decide(&mut self, approved: bool, now: Instant) -> Option<Value> {
        self.tick(now);
        let review = self.review.take()?;
        let status = self.status.as_ref()?;
        if self.pending.is_some() || !status.permits(review.action) {
            return None;
        }
        let msg = json!({"type":review.action.command(),"review_id":review.id.as_str(),
            "expected_base_url":status.base_url,"approved":approved});
        Some(self.send(Request::Decision(review, approved), msg, now))
    }

    fn clear(&mut self, reason: &'static str) {
        *self = Self {
            notice: Some(reason),
            ..Default::default()
        };
    }

    fn tick(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now >= p.sent + p.timeout)
        {
            self.clear(UNKNOWN);
        } else if self.review.as_ref().is_some_and(|r| now >= r.expires) {
            self.clear(EXPIRED);
        }
    }

    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
        {
            return false;
        }
        self.clear(UNKNOWN);
        true
    }

    pub(super) fn receive(&mut self, msg: &Value, now: Instant) -> bool {
        self.tick(now);
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
        {
            return false;
        }
        if self.apply(msg, now).is_none() {
            self.clear(UNKNOWN);
        }
        true
    }

    fn apply(&mut self, msg: &Value, now: Instant) -> Option<()> {
        let pending = self.pending.take()?;
        if msg["type"] != "searxng:status" || msg["ok"] != true {
            return None;
        }
        let state = Status::parse(msg)?;
        match pending.request {
            Request::Snapshot
                if msg["operation"] == "snapshot"
                    && msg.get("review_id").is_none()
                    && msg.get("approved").is_none()
                    && msg.get("action").is_none() => {}
            Request::Review(action)
                if msg["operation"] == "review"
                    && msg["action"] == action.id()
                    && msg.get("approved").is_none()
                    && state.permits(action)
                    && self.status.as_ref()?.same_service(&state) =>
            {
                let ms = msg["expires_in_ms"]
                    .as_u64()
                    .filter(|v| (1..=120000).contains(v))?;
                let expires = pending.sent + Duration::from_millis(ms);
                let id = msg["review_id"]
                    .as_str()
                    .filter(|s| crate::local_models::hex(s, 64))?;
                if expires <= now {
                    return None;
                }
                self.review = Some(Review {
                    action,
                    id: Zeroizing::new(id.to_owned()),
                    expires,
                });
            }
            Request::Decision(review, approved)
                if msg["operation"] == "decision"
                    && msg["action"] == review.action.id()
                    && msg["review_id"] == review.id.as_str()
                    && msg["approved"] == approved
                    && self.status.as_ref()?.same_service(&state) =>
            {
                self.notice = Some(if approved {
                    "Host responded. Check the reported state below. Refresh before another action."
                } else {
                    "Review cancelled. Refresh before another action."
                });
            }
            _ => return None,
        }
        self.status = Some(state);
        Some(())
    }
}
