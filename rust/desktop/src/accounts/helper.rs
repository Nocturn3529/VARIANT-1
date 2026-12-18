use super::{Accounts, CHECK, Stage, nonce};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Connection {
    Disabled,
    Unchecked,
    Listed,
    Unavailable,
}

#[derive(Clone, Copy)]
pub(super) struct Service {
    pub connection: Connection,
    pub key_revision: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Helper {
    Ollama,
    Hermes,
    LmStudio,
}

impl Helper {
    pub const ALL: [Self; 3] = [Self::Ollama, Self::Hermes, Self::LmStudio];

    pub fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::Hermes => "hermes",
            Self::LmStudio => "lmstudio",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama Desktop Cloud",
            Self::Hermes => "Hermes Agent (Nous OAuth)",
            Self::LmStudio => "LM Studio",
        }
    }

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434/v1",
            Self::Hermes => "http://127.0.0.1:8645/v1",
            Self::LmStudio => "http://127.0.0.1:1234/v1",
        }
    }

    pub(super) fn config(self, frame: &Value) -> Option<Service> {
        let mut providers = frame["providers"]
            .as_array()?
            .iter()
            .filter(|row| row["name"] == self.id());
        let row = providers.next()?;
        if providers.next().is_some()
            || row["custom"] != false
            || row["origin"] != "builtin"
            || row["auth_style"] != "desktop"
            || row["api_style"] != "openai.chat_completions"
            || row["base_url"] != self.endpoint()
            || row.get("base_url_editable").is_some_and(|v| v != false)
        {
            return None;
        }
        let methods = row["auth_methods"].as_array()?.as_slice();
        let mut enabled = row["desktop_check"].as_bool()?;
        let mut key_revision = None;
        if self == Self::LmStudio {
            let editable = match methods {
                [] => false,
                [method] if method == "api_key" => true,
                _ => return None,
            };
            match (
                row["credential_count"].as_u64()?,
                row["api_key_configured"].as_bool()?,
            ) {
                (0, false) => {}
                (1.., true) if editable && enabled => {
                    key_revision = frame["credential_revision_by_provider"][self.id()].as_u64();
                    enabled = key_revision.is_some();
                }
                _ => enabled = false,
            }
        } else if !methods.is_empty()
            || row.get("api_key_configured").is_some_and(|v| v != false)
            || row.get("credential_count").is_some_and(|v| v != 0)
        {
            return None;
        }
        Some(Service {
            connection: if enabled {
                Connection::parse(&row["connection"])?
            } else {
                Connection::Disabled
            },
            key_revision,
        })
    }
}

impl Connection {
    pub(super) fn parse(view: &Value) -> Option<Self> {
        let checked = view["checked_at"].as_f64()?;
        match view["state"].as_str()? {
            "unchecked" if checked == 0. => Some(Self::Unchecked),
            "service_ready" if checked > 0. => Some(Self::Listed),
            "unavailable" if checked > 0. => Some(Self::Unavailable),
            _ => None,
        }
    }
}

impl Accounts {
    pub fn helper(&self, helper: Helper) -> Option<Connection> {
        Some(self.helpers[helper as usize]?.connection)
    }

    pub fn uses_saved_key(&self, helper: Helper) -> bool {
        self.helpers[helper as usize].is_some_and(|row| row.key_revision.is_some())
    }

    pub fn check_helper(&mut self, helper: Helper, now: Instant) -> Option<Value> {
        let service = self.helpers[helper as usize]?;
        if !matches!(self.stage, Stage::Ready) || service.connection == Connection::Disabled {
            return None;
        }
        self.notice = None;
        if let Some(revision) = service.key_revision {
            self.stage = Stage::ReviewLmStudio {
                revision,
                expires: now + Duration::from_secs(120),
            };
            return None;
        }
        Some(self.dispatch_check(helper, now))
    }

    pub fn confirm_lm_studio(&mut self, now: Instant) -> Option<Value> {
        let Stage::ReviewLmStudio { revision, expires } = self.stage else {
            return None;
        };
        if expires <= now
            || !self.helpers[Helper::LmStudio as usize].is_some_and(|s| {
                s.connection != Connection::Disabled && s.key_revision == Some(revision)
            })
        {
            return Some(self.refresh(
                now,
                Some("Review expired. Check the current LM Studio settings."),
            ));
        }
        let mut command = self.dispatch_check(Helper::LmStudio, now);
        command["expected_revision"] = revision.into();
        command["use_saved_key"] = true.into();
        Some(command)
    }

    fn dispatch_check(&mut self, helper: Helper, now: Instant) -> Value {
        let id = nonce();
        self.stage = Stage::CheckingHelper {
            helper,
            id: id.clone(),
            deadline: now
                + if helper == Helper::LmStudio {
                    Duration::from_secs(30)
                } else {
                    CHECK
                },
        };
        json!({"type":"cloud:provider:check","provider":helper.id(),"request_id":id,"check_desktop":true})
    }

    pub fn take_model_refresh(&mut self) -> bool {
        std::mem::take(&mut self.refresh_models)
    }
}
