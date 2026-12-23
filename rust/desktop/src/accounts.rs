pub(crate) mod access;
#[cfg(test)]
mod access_tests;
pub(crate) mod endpoints;
pub(crate) mod foundry;
#[cfg(test)]
mod foundry_tests;
#[cfg(all(unix, not(feature = "bundled")))]
pub(crate) mod google;
mod helper;
#[cfg(test)]
mod helper_tests;
mod key_catalog;
#[cfg(test)]
mod key_tests;
pub(crate) mod keys;
pub(crate) use helper::{Connection, Helper};
#[cfg(not(feature = "bundled"))]
mod personal;
#[cfg(all(not(feature = "bundled"), any(test, feature = "smoke")))]
pub(crate) mod personal_fixture;
#[cfg(all(test, not(feature = "bundled")))]
mod personal_tests;
mod wire;
pub(crate) mod workspace;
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
pub(crate) enum Provider {
    MiniMaxGlobal,
    MiniMaxChina,
    Codex,
    Workspace,
    #[cfg(not(feature = "bundled"))]
    Xai,
    #[cfg(all(unix, not(feature = "bundled")))]
    Google,
}

impl Provider {
    pub const ALL: [Self;
        4 + cfg!(not(feature = "bundled")) as usize
            + cfg!(all(unix, not(feature = "bundled"))) as usize] = [
        Self::MiniMaxGlobal,
        Self::MiniMaxChina,
        Self::Codex,
        Self::Workspace,
        #[cfg(not(feature = "bundled"))]
        Self::Xai,
        #[cfg(all(unix, not(feature = "bundled")))]
        Self::Google,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::MiniMaxGlobal => "minimax-oauth",
            Self::MiniMaxChina => "minimax-oauth-cn",
            Self::Codex => "openai-codex",
            Self::Workspace => workspace::ID,
            #[cfg(all(unix, not(feature = "bundled")))]
            Self::Google => google::ID,
            #[cfg(not(feature = "bundled"))]
            Self::Xai => "xai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MiniMaxGlobal => "MiniMax Global",
            Self::MiniMaxChina => "MiniMax China",
            Self::Codex => "OpenAI Codex",
            Self::Workspace => "OpenCode Go Workspace",
            #[cfg(all(unix, not(feature = "bundled")))]
            Self::Google => "Google AI (Antigravity)",
            #[cfg(not(feature = "bundled"))]
            Self::Xai => "xAI",
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Self::MiniMaxGlobal => "api.minimax.io",
            Self::MiniMaxChina => "api.minimaxi.com",
            Self::Codex => "auth.openai.com",
            Self::Workspace => "opencode.ai",
            #[cfg(all(unix, not(feature = "bundled")))]
            Self::Google => "accounts.google.com",
            #[cfg(not(feature = "bundled"))]
            Self::Xai => "auth.x.ai · accounts.x.ai",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Status {
    #[cfg(all(unix, not(feature = "bundled")))]
    pub google_client: Option<String>,
    #[cfg(not(feature = "bundled"))]
    pub personal: Option<personal::Personal>,
    revision: u64,
    pub available: bool,
    pub stored: bool,
    pub connected: bool,
    pub usable: bool,
    pub needs_refresh: bool,
}

pub(crate) struct Verification {
    pub code: Option<Zeroizing<String>>,
    pub address: Zeroizing<String>,
    pub expires: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    #[cfg(all(unix, not(feature = "bundled")))]
    CheckGoogle,
    Connect,
    Disconnect,
}

#[derive(Clone)]
pub(crate) struct Review {
    #[cfg(all(unix, not(feature = "bundled")))]
    pub allow_free_enrollment: bool,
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
    ReviewKey(Box<keys::Review>),
    SavingKey {
        id: String,
        provider: &'static str,
        operation: keys::Operation,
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
        if !matches!(self.stage, Stage::Ready)
            || !status.available
            || (action == Action::Disconnect && !status.stored)
        {
            return;
        }
        #[cfg(all(unix, not(feature = "bundled")))]
        if action == Action::CheckGoogle
            && (provider != Provider::Google || !status.stored || !status.connected)
        {
            return;
        }
        self.notice = None;
        self.stage = Stage::Review(Review {
            #[cfg(all(unix, not(feature = "bundled")))]
            allow_free_enrollment: false,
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
        if review.expires <= now || self.status(review.provider) != Some(&review.status) {
            return Some(self.refresh(
                now,
                Some("Review expired. Check the current account first."),
            ));
        }
        let id = nonce();
        let mut command = json!({"provider":review.provider.id(),"request_id":id,"expected_revision":review.status.revision});
        match review.action {
            #[cfg(all(unix, not(feature = "bundled")))]
            Action::CheckGoogle => command["type"] = "cloud:provider:check".into(),
            Action::Connect => {
                command["type"] = "cloud:oauth:start".into();
                command["open_browser"] = false.into();
            }
            Action::Disconnect => command["type"] = "cloud:oauth:disconnect".into(),
        }
        #[cfg(not(feature = "bundled"))]
        if review.provider == Provider::Xai {
            let personal = review.status.personal?;
            command["personal_use_confirmed"] = true.into();
            command["expected_policy"] = personal.policy.into();
            if review.action == Action::Disconnect {
                command["accept_key_fallback"] = personal.key_after_disconnect.into();
            }
        }
        #[cfg(all(unix, not(feature = "bundled")))]
        if review.provider == Provider::Google {
            command["expected_client_id"] = json!(review.status.google_client.as_deref()?);
            if review.action == Action::Connect {
                command["allow_free_enrollment"] = review.allow_free_enrollment.into();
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
                let notice = match (review.action, reply.body) {
                    #[cfg(all(unix, not(feature = "bundled")))]
                    (Action::CheckGoogle, Body::GoogleChecked(available)) => {
                        self.refresh_models = true;
                        if available {
                            "Google AI returned a model list. Individual models have not been tested."
                        } else {
                            "Google AI access could not be confirmed. Check the sign-in before trying again."
                        }
                    }
                    #[cfg(all(unix, not(feature = "bundled")))]
                    (Action::Connect, Body::Error) if review.allow_free_enrollment => {
                        "Sign-in could not be confirmed. Check your Google AI account before requesting enrollment again."
                    }
                    #[cfg(all(unix, not(feature = "bundled")))]
                    (Action::Connect, Body::EnrollmentUnconfirmed) => google::UNCERTAIN,
                    (Action::Connect, Body::Challenge(challenge))
                        if verification.is_none() && challenge.expires > now =>
                    {
                        #[cfg(all(unix, not(feature = "bundled")))]
                        if review.provider == Provider::Google
                            && !review
                                .status
                                .google_client
                                .as_deref()
                                .is_some_and(|client| {
                                    google::valid_address(&challenge.address, client)
                                })
                        {
                            self.notice = Some(
                                "The Google sign-in details did not match the reviewed client. Canceling sign-in.",
                            );
                            return self.cancel(now);
                        }
                        *deadline = challenge.expires;
                        *verification = Some(challenge);
                        return None;
                    }
                    (Action::Connect, Body::Complete) => {
                        "Sign-in finished. Check the account status below."
                    }
                    (Action::Disconnect, Body::RevocationUnconfirmed)
                        if review.provider == Provider::Workspace =>
                    {
                        "Workspace removed from this profile. Token revocation is unconfirmed. Check OpenCode Console."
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
            Stage::Canceling { provider, .. } if reply.provider == Some(*provider) => {
                let notice = match reply.body {
                    #[cfg(all(unix, not(feature = "bundled")))]
                    Body::EnrollmentUnconfirmed => google::UNCERTAIN,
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
