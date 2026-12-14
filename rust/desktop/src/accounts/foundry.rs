use super::{Accounts, Stage, nonce};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const ID: &str = "azure-foundry";
pub const KEY_LIMIT: usize = 16 * 1024;

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub base: String,
    pub model: String,
}

fn valid_base(value: &str) -> bool {
    if !value.starts_with("https://")
        || value.len() > 500
        || value.ends_with('/')
        || !value.is_ascii()
        || value.contains(['@', '?', '#', '%', '\\'])
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    let Some(name) = parsed.domain() else {
        return false;
    };
    parsed.port().is_none()
        && parsed.as_str().trim_end_matches('/') == value
        && name.contains('.')
        && value[8..].split('/').skip(1).all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
        })
        && name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl Target {
    fn parse(row: &Value) -> Option<Self> {
        let target = Self {
            base: row["base_url"].as_str()?.into(),
            model: row["model"].as_str()?.into(),
        };
        (target == Self::default() || target.problem().is_none()).then_some(target)
    }

    pub fn problem(&self) -> Option<&'static str> {
        if !valid_base(&self.base) {
            return Some(
                "Use a lowercase HTTPS host and an optional path. Omit the trailing slash, port, query and fragment.",
            );
        }
        let lower = self.model.to_ascii_lowercase();
        if ["fernet:", "dpapi:", "plain:"]
            .iter()
            .any(|prefix| lower.contains(prefix))
            || !(1..=300).contains(&self.model.len())
            || !self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
        {
            return Some("Use 1–300 letters, digits or . _ - / : for the deployed model ID.");
        }
        None
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Foundry {
    pub target: Target,
    pub keys: u64,
    pub editable: bool,
    pub usable: bool,
    pub configured: bool,
    revision: u64,
}

impl Foundry {
    pub(super) fn parse(frame: &Value) -> Option<Self> {
        let mut rows = frame["providers"]
            .as_array()?
            .iter()
            .filter(|r| r["name"] == ID);
        let row = rows.next()?;
        if rows.next().is_some()
            || row["custom"] != false
            || row["origin"] != "builtin"
            || row["auth_style"] != "api_key"
            || row["api_style"] != "openai.chat_completions"
            || row["foundry_setup"] != true
            || row["base_url_editable"] != true
        {
            return None;
        }
        let editable = match row["auth_methods"].as_array()?.as_slice() {
            [] => false,
            [method] if method == "api_key" => true,
            _ => return None,
        };
        let keys = row["credential_count"].as_u64()?;
        let usable = row["api_key_configured"].as_bool()?;
        let target = Target::parse(row)?;
        let configured = row["configured"].as_bool()?;
        if usable && keys == 0
            || target.base.is_empty() && (keys > 0 || editable)
            || configured && !usable
        {
            return None;
        }
        Some(Self {
            revision: frame["credential_revision_by_provider"][ID].as_u64()?,
            configured,
            keys,
            usable,
            editable,
            target,
        })
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum Operation {
    Save,
    SetKey,
    Clear,
}

pub(crate) struct Review {
    original: Foundry,
    pub operation: Operation,
    pub target: Target,
    pub key: Zeroizing<String>,
    pub expires: Instant,
}

impl Review {
    pub fn ready(&self) -> bool {
        self.operation != Operation::SetKey
            || ((1..=KEY_LIMIT).contains(&self.key.len())
                && self.key.bytes().all(|b| b.is_ascii_graphic() && b != b','))
    }
}

pub(super) struct Receipt {
    operation: Operation,
    revision: Option<u64>,
    target: Option<Target>,
}

impl Receipt {
    pub(super) fn parse(frame: &Value) -> Option<Self> {
        if frame["provider"] != ID {
            return None;
        }
        let (operation, ok) = match frame["type"].as_str()? {
            "cloud:foundry:saved" => (Operation::Save, frame["ok"].as_bool()?),
            kind @ ("cloud:credential:accepted" | "cloud:credential:rejected") => {
                let op = match frame["operation"].as_str()? {
                    "set" => Operation::SetKey,
                    "clear" => Operation::Clear,
                    _ => return None,
                };
                (op, kind == "cloud:credential:accepted")
            }
            _ => return None,
        };
        Some(Self {
            operation,
            revision: if ok {
                Some(frame["revision"].as_u64()?)
            } else {
                None
            },
            target: if ok && operation == Operation::Save {
                Some(Target::parse(frame)?)
            } else {
                None
            },
        })
    }
}

impl Accounts {
    pub fn edit_foundry(&mut self) {
        if matches!(self.stage, Stage::Ready)
            && let Some(row) = &self.foundry
        {
            self.notice = None;
            self.stage = Stage::EditFoundry(row.target.clone());
        }
    }

    pub fn review_foundry(&mut self, operation: Operation, now: Instant) {
        let Some(row) = &self.foundry else { return };
        let target = match (&self.stage, operation) {
            (Stage::EditFoundry(edit), Operation::Save)
                if edit.problem().is_none()
                    && *edit != row.target
                    && (row.keys == 0 || row.target.base == edit.base) =>
            {
                edit.clone()
            }
            (Stage::Ready, Operation::SetKey) if row.editable && row.target.problem().is_none() => {
                row.target.clone()
            }
            (Stage::Ready, Operation::Clear) if row.editable && row.keys > 0 => row.target.clone(),
            _ => return,
        };
        self.notice = None;
        self.stage = Stage::ReviewFoundry(Box::new(Review {
            original: row.clone(),
            operation,
            target,
            key: Zeroizing::default(),
            expires: now + Duration::from_secs(120),
        }));
    }

    pub fn confirm_foundry(&mut self, now: Instant) -> Option<Value> {
        let Stage::ReviewFoundry(review) = &mut self.stage else {
            return None;
        };
        if now >= review.expires || self.foundry.as_ref() != Some(&review.original) {
            return Some(self.refresh(
                now,
                Some("Foundry review expired. Check the current settings."),
            ));
        }
        if !review.ready() {
            return None;
        }
        let id = nonce();
        let mut command =
            json!({"provider":ID,"request_id":id,"expected_revision":review.original.revision});
        match review.operation {
            Operation::Save => {
                command["type"] = "cloud:foundry:save".into();
                command["approved"] = true.into();
                command["base_url"] = review.target.base.clone().into();
                command["model"] = review.target.model.clone().into();
            }
            Operation::SetKey => {
                command["type"] = "cloud:credential:set".into();
                command["base_url"] = review.target.base.clone().into();
                command["key"] = std::mem::take(&mut *review.key).into();
            }
            Operation::Clear => command["type"] = "cloud:credential:clear".into(),
        }
        self.stage = Stage::SavingFoundry {
            id,
            operation: review.operation,
            target: review.target.clone(),
            deadline: now + Duration::from_secs(30),
        };
        Some(command)
    }

    pub(super) fn foundry_reply(&mut self, reply: Receipt, now: Instant) -> Option<Value> {
        let Stage::SavingFoundry {
            operation, target, ..
        } = &self.stage
        else {
            return None;
        };
        if *operation != reply.operation {
            return None;
        }
        let Some(revision) = reply.revision else {
            return Some(self.refresh(
                now,
                Some("The host declined this change. Check the endpoint, model and saved keys."),
            ));
        };
        if self.foundry.as_ref()?.revision.checked_add(1) != Some(revision)
            || *operation == Operation::Save && reply.target.as_ref() != Some(target)
        {
            self.uncertain();
            return None;
        }
        let notice = match operation {
            Operation::Save => "Foundry endpoint and model saved.",
            Operation::SetKey => "Foundry API key saved.",
            Operation::Clear => "Foundry API keys removed from this profile.",
        };
        let cmd = self.refresh(now, Some(notice));
        self.refresh_models = true;
        Some(cmd)
    }
}
