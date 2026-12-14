mod wire;
pub(crate) use wire::{Reply, intercept, parse};

use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const PREFIX: &str = "native-accounts-";
const CHECK: Duration = Duration::from_secs(15);

fn nonce() -> String {
    format!("{PREFIX}{}", Uuid::new_v4())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    Global,
    China,
}

impl Region {
    pub const ALL: [Self; 2] = [Self::Global, Self::China];

    fn id(self) -> &'static str {
        match self {
            Self::Global => "minimax-oauth",
            Self::China => "minimax-oauth-cn",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "MiniMax Global",
            Self::China => "MiniMax China",
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Self::Global => "api.minimax.io",
            Self::China => "api.minimaxi.com",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Status {
    revision: u64,
    pub available: bool,
    pub stored: bool,
    pub connected: bool,
    pub usable: bool,
    pub needs_refresh: bool,
}

pub(crate) struct Device {
    pub code: Zeroizing<String>,
    pub address: Zeroizing<String>,
    pub expires: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Connect,
    Disconnect,
}

#[derive(Clone, Copy)]
pub(crate) struct Review {
    pub region: Region,
    pub action: Action,
    revision: u64,
    expires: Instant,
}

pub(crate) enum Stage {
    Checking {
        id: String,
        deadline: Instant,
    },
    Ready,
    Review(Review),
    Waiting {
        id: String,
        review: Review,
        deadline: Instant,
        device: Option<Device>,
    },
    Canceling {
        id: String,
        region: Region,
        deadline: Instant,
    },
    Uncertain,
}

pub(crate) struct Accounts {
    pub stage: Stage,
    rows: [Option<Status>; 2],
    pub notice: Option<&'static str>,
}

impl Accounts {
    pub fn open(now: Instant) -> (Self, Value) {
        let id = nonce();
        let get = json!({"type":"config:get","request_id":id});
        (
            Self {
                stage: Stage::Checking {
                    id,
                    deadline: now + CHECK,
                },
                rows: [None, None],
                notice: None,
            },
            get,
        )
    }

    fn refresh(&mut self, now: Instant, notice: Option<&'static str>) -> Value {
        let (new, get) = Self::open(now);
        *self = new;
        self.notice = notice;
        get
    }

    pub fn reload(&mut self, now: Instant) -> Option<Value> {
        matches!(self.stage, Stage::Ready | Stage::Uncertain).then(|| self.refresh(now, None))
    }

    pub fn status(&self, region: Region) -> Option<Status> {
        self.rows[region as usize]
    }

    pub fn review(&mut self, region: Region, action: Action, now: Instant) {
        let Some(status) = self.status(region) else {
            return;
        };
        if !matches!(self.stage, Stage::Ready)
            || !status.available
            || (action == Action::Disconnect && !status.stored)
        {
            return;
        }
        self.notice = None;
        self.stage = Stage::Review(Review {
            region,
            action,
            revision: status.revision,
            expires: now + Duration::from_secs(120),
        });
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        let Stage::Review(review) = self.stage else {
            return None;
        };
        if review.expires <= now {
            return Some(self.refresh(
                now,
                Some("Review expired. Check the current account first."),
            ));
        }
        let id = nonce();
        let mut command = json!({"provider":review.region.id(),"request_id":id,"expected_revision":review.revision});
        match review.action {
            Action::Connect => {
                command["type"] = "cloud:oauth:start".into();
                command["open_browser"] = false.into();
            }
            Action::Disconnect => command["type"] = "cloud:oauth:disconnect".into(),
        }
        self.stage = Stage::Waiting {
            id,
            review,
            deadline: now + Duration::from_secs(30),
            device: None,
        };
        Some(command)
    }

    pub fn cancel(&mut self, now: Instant) -> Option<Value> {
        match &self.stage {
            Stage::Review(_) => self.stage = Stage::Ready,
            Stage::Waiting { id, review, .. } if review.action == Action::Connect => {
                let region = review.region;
                let command =
                    json!({"type":"cloud:oauth:cancel","provider":region.id(),"request_id":id});
                self.stage = Stage::Canceling {
                    id: id.clone(),
                    region,
                    deadline: now + CHECK,
                };
                return Some(command);
            }
            _ => {}
        }
        None
    }

    fn uncertain(&mut self) {
        self.rows = [None, None];
        self.stage = Stage::Uncertain;
        self.notice = Some("Account status is unconfirmed. Refresh before making another change.");
    }

    pub fn failed(&mut self, cmd: &Value) -> bool {
        let Some(id) = cmd["request_id"]
            .as_str()
            .filter(|id| id.starts_with(PREFIX))
        else {
            return false;
        };
        if self.request_id() == Some(id) {
            self.uncertain();
        }
        true
    }

    fn request_id(&self) -> Option<&str> {
        match &self.stage {
            Stage::Checking { id, .. }
            | Stage::Waiting { id, .. }
            | Stage::Canceling { id, .. } => Some(id),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Option<Value> {
        match &self.stage {
            Stage::Review(review) if now >= review.expires => {
                return Some(self.refresh(now, Some("Review expired.")));
            }
            Stage::Waiting {
                deadline, review, ..
            } if now >= *deadline && review.action == Action::Connect => {
                self.notice = Some("Sign-in timed out.");
                return self.cancel(now);
            }
            Stage::Waiting { deadline, .. }
            | Stage::Checking { deadline, .. }
            | Stage::Canceling { deadline, .. }
                if now >= *deadline =>
            {
                self.uncertain()
            }
            _ => {}
        }
        None
    }

    pub fn receive(&mut self, reply: Reply, now: Instant) -> Option<Value> {
        use wire::Body;
        if self.request_id() != Some(&reply.id) {
            return None;
        }
        if let Some(command) = self.tick(now) {
            return Some(command);
        }
        if matches!(reply.body, Body::Error) && reply.region.is_none() {
            self.uncertain();
            return None;
        }
        match &mut self.stage {
            Stage::Checking { .. } => {
                if let Body::Config(rows) = reply.body {
                    self.rows = rows;
                    self.stage = Stage::Ready;
                } else {
                    self.uncertain();
                }
                None
            }
            Stage::Waiting {
                review,
                deadline,
                device,
                ..
            } if reply.region == Some(review.region) => {
                let notice = match (review.action, reply.body) {
                    (Action::Connect, Body::Challenge(challenge))
                        if device.is_none() && challenge.expires > now =>
                    {
                        *deadline = challenge.expires;
                        *device = Some(challenge);
                        return None;
                    }
                    (Action::Connect, Body::Complete) => {
                        "Sign-in finished. Check the account status below."
                    }
                    (Action::Disconnect, Body::Disconnected) => {
                        "Account removed from this profile."
                    }
                    (Action::Connect, Body::Invalid) => {
                        self.notice =
                            Some("The verification details were invalid. Canceling sign-in.");
                        return self.cancel(now);
                    }
                    (_, Body::Busy) => "An account change is already in progress.",
                    (_, Body::Error) => "The host couldn’t confirm this account change.",
                    (Action::Connect, Body::Canceled(true)) => "Sign-in canceled.",
                    _ => return None,
                };
                Some(self.refresh(now, Some(notice)))
            }
            Stage::Canceling { region, .. } if reply.region == Some(*region) => {
                let notice = match reply.body {
                    Body::Canceled(true) => "Sign-in canceled.",
                    Body::Canceled(false) | Body::Complete | Body::Error => {
                        "Cancellation wasn’t confirmed. Check the account status below."
                    }
                    _ => return None,
                };
                Some(self.refresh(now, Some(notice)))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
