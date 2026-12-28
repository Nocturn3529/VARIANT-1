pub(crate) mod access;
#[cfg(test)]
mod access_tests;
mod chatgpt;
pub(crate) mod endpoints;
#[cfg(any(test, feature = "smoke"))]
pub(crate) mod fixture;
pub(crate) mod foundry;
#[cfg(test)]
mod foundry_tests;
mod helper;
#[cfg(test)]
mod helper_tests;
mod key_catalog;
#[cfg(test)]
mod key_tests;
pub(crate) mod keys;
pub(crate) use helper::{Connection, Helper};
mod wire;
pub(crate) use wire::{Reply, intercept, parse};

use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const PREFIX: &str = "native-accounts-";
const CHECK: Duration = Duration::from_secs(15);
pub(crate) const MAX_REGISTRATIONS: usize = 32;
pub(crate) const PLAN_REQUIRED: &str = "ChatGPT plan access wasn’t granted. Review VARIANT-1 access and available credits in ChatGPT settings.";

fn nonce() -> String {
    format!("{PREFIX}{}", Uuid::new_v4())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    ChatGpt,
    MiniMaxGlobal,
    MiniMaxChina,
    Codex,
    Workspace,
    Xai,
    Google,
}

impl Provider {
    pub const ALL: [Self; 7] = [
        Self::ChatGpt,
        Self::MiniMaxGlobal,
        Self::MiniMaxChina,
        Self::Codex,
        Self::Workspace,
        Self::Xai,
        Self::Google,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt",
            Self::MiniMaxGlobal => "minimax-oauth",
            Self::MiniMaxChina => "minimax-oauth-cn",
            Self::Codex => "openai-codex",
            Self::Workspace => "opencode-go-workspace",
            Self::Google => "google-antigravity-native",
            Self::Xai => "xai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT",
            Self::MiniMaxGlobal => "MiniMax Global",
            Self::MiniMaxChina => "MiniMax China",
            Self::Codex => "OpenAI Codex",
            Self::Workspace => "OpenCode Go Workspace",
            Self::Google => "Google Antigravity",
            Self::Xai => "xAI",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    pub id: String,
    pub active: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Status {
    pub registrations: Vec<Registration>,
    revision: u64,
    pub available: bool,
    pub local_removal_only: bool,
    pub stored: bool,
    pub connected: bool,
    pub usable: bool,
    pub needs_refresh: bool,
}

impl Status {
    fn permits(&self, provider: Provider, action: Action) -> bool {
        self.available
            && match action {
                Action::Connect => provider == Provider::ChatGpt && !self.stored,
                Action::Check => provider == Provider::ChatGpt && self.stored && self.connected,
                Action::Disconnect => self.stored,
            }
    }
}

pub(crate) struct Verification {
    pub address: Zeroizing<String>,
    pub expires: Instant,
    new_registration: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Check,
    Connect,
    Disconnect,
}

#[derive(Clone)]
pub(crate) struct Review {
    pub registration_id: String,
    pub provider: Provider,
    pub action: Action,
    pub status: Status,
    expires: Instant,
}

pub(crate) enum Stage {
    Checking {
        id: String,
        deadline: Instant,
    },
    CheckingHelper {
        helper: Helper,
        id: String,
        deadline: Instant,
    },
    Ready,
    ReadingAccess {
        id: String,
        deadline: Instant,
        expected: Option<access::Scopes>,
    },
    EditAccess(access::Selection),
    ReviewAccess {
        edit: access::Selection,
        expires: Instant,
    },
    SavingAccess {
        id: String,
        deadline: Instant,
        next: access::Scopes,
    },
    AccessUnavailable,
    Endpoints(Box<endpoints::Panel>),
    Keys(String),
    ManageKeys(&'static str),
    ReviewGo {
        original: Box<keys::Profile>,
        expires: Instant,
    },
    ListingGo {
        id: String,
        deadline: Instant,
    },
    ReviewKey(Box<keys::Review>),
    SavingKey {
        id: String,
        provider: &'static str,
        operation: keys::Operation,
        expected: Option<serde_json::Value>,
        revision: u64,
        deadline: Instant,
    },
    EditFoundry(foundry::Target),
    ReviewFoundry(Box<foundry::Review>),
    SavingFoundry {
        id: String,
        operation: foundry::Operation,
        target: foundry::Target,
        deadline: Instant,
    },
    ReviewLmStudio {
        revision: u64,
        expires: Instant,
    },
    Review(Review),
    Waiting {
        id: String,
        review: Review,
        deadline: Instant,
        verification: Option<Verification>,
    },
    Canceling {
        id: String,
        provider: Provider,
        deadline: Instant,
    },
    Uncertain,
}

pub(crate) struct Accounts {
    pub stage: Stage,
    pub keys: Vec<keys::Profile>,
    key_return: Option<&'static str>,
    pub foundry: Option<foundry::Foundry>,
    helpers: [Option<helper::Service>; Helper::ALL.len()],
    refresh_models: bool,
    pub welcome: bool,
    rows: [Option<Status>; Provider::ALL.len()],
    pub notice: Option<&'static str>,
}

impl Accounts {
    pub fn open(now: Instant) -> (Self, Value) {
        let id = nonce();
        let get = json!({"type":"config:get","request_id":id});
        (
            Self {
                keys: Vec::new(),
                key_return: None,
                foundry: None,
                helpers: [None; Helper::ALL.len()],
                refresh_models: false,
                welcome: false,
                stage: Stage::Checking {
                    id,
                    deadline: now + CHECK,
                },
                rows: [const { None }; Provider::ALL.len()],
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

    pub fn status(&self, provider: Provider) -> Option<&Status> {
        self.rows[provider as usize].as_ref()
    }

    pub fn review(&mut self, provider: Provider, action: Action, now: Instant) {
        let Some(status) = self.status(provider).cloned() else {
            return;
        };
        if !matches!(self.stage, Stage::Ready) || !status.permits(provider, action) {
            return;
        }
        self.notice = None;
        self.stage = Stage::Review(Review {
            registration_id: status
                .registrations
                .first()
                .map_or_else(String::new, |r| r.id.clone()),
            provider,
            action,
            status,
            expires: now + Duration::from_secs(120),
        });
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        let Stage::Review(review) = &self.stage else {
            return None;
        };
        if review.expires <= now
            || self.status(review.provider) != Some(&review.status)
            || !review.status.permits(review.provider, review.action)
            || (review.action == Action::Connect
                && review.registration_id.is_empty()
                && review.status.registrations.len() >= MAX_REGISTRATIONS)
            || (review.action == Action::Connect
                && !review.registration_id.is_empty()
                && !review
                    .status
                    .registrations
                    .iter()
                    .any(|r| r.id == review.registration_id))
        {
            return Some(self.refresh(
                now,
                Some("Review expired. Check the current account first."),
            ));
        }
        let id = nonce();
        let mut command = json!({"provider":review.provider.id(),"request_id":id,"expected_revision":review.status.revision});
        match review.action {
            Action::Check => command["type"] = "cloud:provider:check".into(),
            Action::Connect => {
                command["type"] = "cloud:oauth:start".into();
                command["open_browser"] = false.into();
                command["registration_id"] = review.registration_id.clone().into();
            }
            Action::Disconnect => {
                command["type"] = "cloud:oauth:disconnect".into();
                if review.status.local_removal_only {
                    command["local_removal_only"] = true.into();
                }
            }
        }
        self.stage = Stage::Waiting {
            id,
            review: review.clone(),
            deadline: now + Duration::from_secs(30),
            verification: None,
        };
        Some(command)
    }

    pub fn cancel(&mut self, now: Instant) -> Option<Value> {
        match &self.stage {
            Stage::ReviewGo { original, .. } => self.stage = Stage::ManageKeys(original.id),
            Stage::ReviewKey(review) => self.stage = Stage::ManageKeys(review.original.id),
            Stage::ManageKeys(_) => self.stage = Stage::Keys(String::new()),
            Stage::Keys(_)
            | Stage::Review(_)
            | Stage::ReviewLmStudio { .. }
            | Stage::EditFoundry(_)
            | Stage::ReviewFoundry(_) => self.stage = Stage::Ready,
            Stage::Waiting { id, review, .. } if review.action == Action::Connect => {
                let provider = review.provider;
                let command =
                    json!({"type":"cloud:oauth:cancel","provider":provider.id(),"request_id":id});
                self.stage = Stage::Canceling {
                    id: id.clone(),
                    provider,
                    deadline: now + CHECK,
                };
                return Some(command);
            }
            _ => {}
        }
        None
    }

    fn uncertain(&mut self) {
        if matches!(
            self.stage,
            Stage::ReadingAccess { .. } | Stage::SavingAccess { .. }
        ) {
            self.stage = Stage::AccessUnavailable;
            self.notice =
                Some("Credential access is unconfirmed. Refresh to check the saved settings.");
            return;
        }
        self.keys.clear();
        self.key_return = None;
        self.foundry = None;
        self.helpers = [None; Helper::ALL.len()];
        self.refresh_models = false;
        self.welcome = false;
        self.rows = [const { None }; Provider::ALL.len()];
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
            Stage::Endpoints(panel) => panel.request_id(),
            Stage::Checking { id, .. }
            | Stage::ReadingAccess { id, .. }
            | Stage::SavingAccess { id, .. }
            | Stage::ListingGo { id, .. }
            | Stage::SavingKey { id, .. }
            | Stage::SavingFoundry { id, .. }
            | Stage::CheckingHelper { id, .. }
            | Stage::Waiting { id, .. }
            | Stage::Canceling { id, .. } => Some(id),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Option<Value> {
        if let Stage::Endpoints(panel) = &mut self.stage {
            return panel.tick(now);
        }
        match &self.stage {
            Stage::ReviewAccess { expires, .. } if now >= *expires => {
                return Some(self.read_access(
                    now,
                    None,
                    Some("Review expired. Check your choices again."),
                ));
            }
            Stage::ReviewGo { expires, .. } if now >= *expires => {
                return Some(self.refresh(now, Some("Review expired. Check your Go keys again.")));
            }
            Stage::ReviewKey(review) if now >= review.expires => {
                return Some(self.refresh(
                    now,
                    Some("Key review expired. Review the current keys again."),
                ));
            }
            Stage::ReviewFoundry(review) if now >= review.expires => {
                return Some(self.refresh(now, Some("Foundry review expired.")));
            }
            Stage::Review(Review { expires, .. }) | Stage::ReviewLmStudio { expires, .. }
                if now >= *expires =>
            {
                return Some(self.refresh(now, Some("Review expired.")));
            }
            Stage::Waiting {
                deadline, review, ..
            } if now >= *deadline && review.action == Action::Connect => {
                self.notice = Some("Sign-in timed out.");
                return self.cancel(now);
            }
            Stage::Waiting { deadline, .. }
            | Stage::ReadingAccess { deadline, .. }
            | Stage::SavingAccess { deadline, .. }
            | Stage::ListingGo { deadline, .. }
            | Stage::SavingKey { deadline, .. }
            | Stage::SavingFoundry { deadline, .. }
            | Stage::Checking { deadline, .. }
            | Stage::CheckingHelper { deadline, .. }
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
        if let Stage::Endpoints(panel) = &mut self.stage {
            return panel.receive(reply.body, now, &mut self.refresh_models);
        }
        if matches!(reply.body, Body::Error) && reply.provider.is_none() {
            self.uncertain();
            return None;
        }
        match &mut self.stage {
            Stage::Checking { .. } => {
                if let Body::Config(snapshot) = reply.body {
                    self.foundry = snapshot.foundry;
                    self.helpers = snapshot.helpers;
                    self.rows = snapshot.rows;
                    self.welcome &= self
                        .status(Provider::ChatGpt)
                        .is_some_and(|s| s.available && s.connected && s.usable);
                    if self.welcome {
                        self.notice = None;
                    }
                    self.keys = snapshot.keys;
                    self.stage = self
                        .key_return
                        .take()
                        .filter(|id| self.keys.iter().any(|p| p.id == *id))
                        .map_or(Stage::Ready, Stage::ManageKeys);
                } else {
                    self.uncertain();
                }
                None
            }
            Stage::ReadingAccess { expected, .. } => {
                if let Body::Access(status) = reply.body {
                    if let Some(scopes) = expected {
                        self.notice = Some(if *scopes != status.saved {
                            "The saved settings changed. Review the current choices."
                        } else if status.review_required {
                            "Saved access is off. Credential storage still needs attention."
                        } else {
                            "Credential access saved."
                        });
                    }
                    self.stage = Stage::EditAccess(access::Selection {
                        next: status.saved,
                        status,
                    });
                } else {
                    self.uncertain();
                }
                None
            }
            Stage::SavingAccess { next, .. } => {
                if let Body::AccessSaved(ok) = reply.body {
                    let expected = ok.then_some(*next);
                    return Some(self.read_access(
                        now,
                        expected,
                        (!ok).then_some(
                            "Couldn’t save credential access. Check the profile and review again.",
                        ),
                    ));
                }
                None
            }
            Stage::ListingGo { .. } => {
                if let Body::GoListed(listed) = reply.body {
                    self.stage = Stage::ManageKeys(keys::GO);
                    self.refresh_models = listed;
                    self.notice = Some(if listed {
                        "Go models listed. This doesn’t verify your key, remaining quota or billing. Choose a model in the picker."
                    } else {
                        "Couldn’t list Go models. Check your key and workspace in OpenCode Console."
                    });
                }
                None
            }
            Stage::SavingKey { .. } => {
                if let Body::Key(receipt) = reply.body {
                    return self.key_reply(receipt, now);
                }
                None
            }
            Stage::SavingFoundry { .. } => {
                if let Body::Foundry(receipt) = reply.body {
                    return self.foundry_reply(receipt, now);
                }
                None
            }
            Stage::CheckingHelper { helper, .. } => {
                if let Body::HelperChecked(provider, status) = reply.body
                    && *helper == provider
                {
                    self.helpers[provider as usize].as_mut()?.connection = status;
                    self.refresh_models = true;
                    self.stage = Stage::Ready;
                    if status == Connection::Unchecked {
                        self.notice =
                            Some("The host couldn’t complete the desktop provider check.");
                    }
                }
                None
            }
            Stage::Waiting {
                review,
                deadline,
                verification,
                ..
            } if reply.provider == Some(review.provider) => {
                let refresh_models = matches!(
                    (&review.action, &reply.body),
                    (Action::Check, Body::AccountChecked(_))
                        | (Action::Connect, Body::Complete)
                        | (
                            Action::Disconnect,
                            Body::Disconnected | Body::RevocationUnconfirmed
                        )
                );
                let mut welcome = false;
                let notice = match (review.action, reply.body) {
                    (Action::Check, Body::AccountChecked(available)) => {
                        if available {
                            "The provider returned a model list. Individual models have not been tested."
                        } else {
                            "Account access could not be confirmed. Check the sign-in before trying again."
                        }
                    }
                    (Action::Connect, Body::Challenge(challenge))
                        if verification.is_none()
                            && challenge.expires > now
                            && challenge.new_registration == review.registration_id.is_empty() =>
                    {
                        *deadline = challenge.expires;
                        *verification = Some(challenge);
                        return None;
                    }
                    (Action::Connect, Body::Complete) if verification.is_some() => {
                        welcome = review.status.registrations.is_empty();
                        "Sign-in finished. Check the account status below."
                    }
                    (Action::Disconnect, Body::Disconnected | Body::RevocationUnconfirmed)
                        if review.status.local_removal_only =>
                    {
                        "Removed from this profile only. Review remaining app access in ChatGPT settings."
                    }
                    (Action::Disconnect, Body::RevocationUnconfirmed)
                        if review.provider == Provider::ChatGpt =>
                    {
                        "ChatGPT was disconnected locally. Remote revocation is unconfirmed. Review app access in ChatGPT settings."
                    }
                    (Action::Disconnect, Body::RevocationUnconfirmed)
                        if review.provider == Provider::Workspace =>
                    {
                        "Workspace removed from this profile. Token revocation is unconfirmed. Check OpenCode Console."
                    }
                    (Action::Disconnect, Body::Disconnected) => {
                        "Account removed from this profile."
                    }
                    (Action::Connect, Body::Invalid | Body::Challenge(_) | Body::Complete) => {
                        self.notice =
                            Some("The verification details were invalid. Canceling sign-in.");
                        return self.cancel(now);
                    }
                    (Action::Connect, Body::PlanRequired) => PLAN_REQUIRED,
                    (_, Body::Busy) => "An account change is already in progress.",
                    (_, Body::Error) => "The host couldn’t confirm this account change.",
                    (Action::Connect, Body::Canceled(true)) => "Sign-in canceled.",
                    _ => return None,
                };
                let get = self.refresh(now, Some(notice));
                self.welcome = welcome;
                self.refresh_models = refresh_models;
                Some(get)
            }
            Stage::Canceling { provider, .. } if reply.provider == Some(*provider) => {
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
