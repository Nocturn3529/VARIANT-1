use super::{Accounts, Stage, key_catalog::PROVIDERS, nonce};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const KEY_LIMIT: usize = 16 * 1024;

pub(super) fn valid_key(key: &str) -> bool {
    (1..=KEY_LIMIT).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic() && b != b',')
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub id: String,
    pub status: &'static str,
    pub priority: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    pub base: &'static str,
    pub items: Vec<Item>,
    guard: String,
    revision: u64,
}

fn profile(
    config: &Value,
    &(id, base, name): &(&'static str, &'static str, &'static str),
) -> Option<Profile> {
    let mut rows = config["providers"]
        .as_array()?
        .iter()
        .filter(|row| row["name"] == id);
    let row = rows.next()?;
    let offer = &row["api_key_review"];
    let guard = offer["guard"].as_str()?;
    let revision = offer["revision"].as_u64()?;
    let credentials = config["credentials_by_provider"][id].as_array()?;
    let methods = row["auth_methods"].as_array()?;
    let oauth = &config["oauth_by_provider"][id];
    if rows.next().is_some()
        || row["origin"] != "builtin"
        || row["custom"] != false
        || row["auth_style"] != "api_key"
        || !methods.iter().any(|m| m == "api_key")
        || !methods
            .iter()
            .all(|m| m == "api_key" || (id == "xai" && m == "oauth"))
        || row["base_url"] != base
        || row["base_url_editable"] != false
        || offer["base_url"] != base
        || offer["count"].as_u64()? != credentials.len() as u64
        || row["credential_count"] != offer["count"]
        || revision == u64::MAX
        || config["credential_revision_by_provider"][id].as_u64()? != revision
        || guard.len() != 64
        || !guard
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || ((!oauth.is_null() || id == "xai")
            && (oauth["stored"] != false
                || oauth["connected"] != false
                || oauth
                    .get("policy")
                    .is_some_and(|p| p != "subscription_first" && p != "try_both")))
    {
        return None;
    }
    let mut seen = HashSet::new();
    let mut items = Vec::with_capacity(credentials.len());
    for item in credentials {
        let reference = item["id"].as_str()?;
        if !(1..=160).contains(&reference.len())
            || !reference
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || !seen.insert(reference)
            || item
                .get("base_url")
                .is_some_and(|url| url != "" && url != base)
        {
            return None;
        }
        let status = match item["status"].as_str()? {
            "ready" => "Ready",
            "disabled" => "Disabled",
            "cooldown" => "Cooling down",
            "expired" => "Expired",
            "failed" => "Failed",
            "invalid" => "Invalid",
            _ => return None,
        };
        items.push(Item {
            id: reference.to_owned(),
            status: if item["enabled"].as_bool()? {
                status
            } else {
                "Disabled"
            },
            priority: item["priority"].as_i64()?,
        });
    }
    Some(Profile {
        id,
        base,
        name,
        items,
        guard: guard.to_owned(),
        revision,
    })
}

pub(super) fn profiles(config: &Value) -> Vec<Profile> {
    PROVIDERS
        .iter()
        .filter_map(|p| profile(config, p))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Set,
    Add,
    Clear,
    Remove,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Add => "add",
            Self::Clear => "clear",
            Self::Remove => "remove",
        }
    }

    pub fn needs_key(self) -> bool {
        matches!(self, Self::Set | Self::Add)
    }

    fn permits(self, profile: &Profile, selected: Option<&str>) -> bool {
        let count = profile.items.len();
        match self {
            Self::Set => count <= 1 && selected.is_none(),
            Self::Add => count > 0 && selected.is_none(),
            Self::Clear => count == 1 && selected.is_none(),
            Self::Remove => {
                count > 1
                    && profile
                        .items
                        .iter()
                        .any(|v| Some(v.id.as_str()) == selected)
            }
        }
    }
}

pub(crate) struct Review {
    pub original: Profile,
    pub operation: Operation,
    pub selected: Option<String>,
    pub key: Zeroizing<String>,
    pub(super) expires: Instant,
}

impl Review {
    pub fn ready(&self) -> bool {
        self.operation
            .permits(&self.original, self.selected.as_deref())
            && if self.operation.needs_key() {
                valid_key(&self.key)
            } else {
                self.key.is_empty()
            }
    }
}

pub(super) struct Receipt {
    provider: &'static str,
    operation: Operation,
    revision: Option<u64>,
}

impl Receipt {
    pub fn parse(frame: &Value) -> Option<Self> {
        let provider = PROVIDERS.iter().find(|v| frame["provider"] == v.0)?.0;
        let operation = [
            Operation::Set,
            Operation::Add,
            Operation::Clear,
            Operation::Remove,
        ]
        .into_iter()
        .find(|op| frame["operation"] == op.name())?;
        let revision = match frame["type"].as_str()? {
            "cloud:credential:accepted" if frame.get("error").is_none() => {
                Some(frame["revision"].as_u64()?)
            }
            "cloud:credential:rejected" if frame.get("revision").is_none() => None,
            _ => return None,
        };
        Some(Self {
            provider,
            operation,
            revision,
        })
    }
}

impl Accounts {
    pub fn review_key(&mut self, operation: Operation, selected: Option<String>, now: Instant) {
        let Stage::ManageKeys(id) = self.stage else {
            return;
        };
        let Some(row) = self.keys.iter().find(|row| row.id == id) else {
            return;
        };
        if !operation.permits(row, selected.as_deref()) {
            return;
        }
        self.notice = None;
        self.stage = Stage::ReviewKey(Box::new(Review {
            original: row.clone(),
            operation,
            selected,
            key: Zeroizing::new(String::new()),
            expires: now + Duration::from_secs(120),
        }));
    }

    pub fn confirm_key(&mut self, now: Instant) -> Option<Value> {
        let Stage::ReviewKey(review) = &mut self.stage else {
            return None;
        };
        let row = &review.original;
        if now >= review.expires || !self.keys.contains(row) {
            return Some(self.refresh(
                now,
                Some("Key details changed or expired. Review them again."),
            ));
        }
        if !review.ready() {
            return None;
        }
        let id = nonce();
        let operation = review.operation;
        let mut command = json!({"type":"cloud:credential:apply","request_id":id,
            "provider":row.id,"operation":operation.name(),"approved":true,
            "expected_revision":row.revision,"expected_guard":row.guard,"base_url":row.base});
        if operation.needs_key() {
            command["key"] = std::mem::take(&mut *review.key).into();
        } else if let Some(reference) = review.selected.take() {
            command["credential_id"] = reference.into();
        }
        self.stage = Stage::SavingKey {
            id,
            provider: row.id,
            operation,
            revision: row.revision,
            deadline: now + Duration::from_secs(30),
        };
        Some(command)
    }

    pub(super) fn key_reply(&mut self, receipt: Receipt, now: Instant) -> Option<Value> {
        let Stage::SavingKey {
            provider,
            operation,
            revision,
            ..
        } = self.stage
        else {
            return None;
        };
        if receipt.provider != provider || receipt.operation != operation {
            return None;
        }
        let message = match receipt.revision {
            Some(next) if revision.checked_add(1) == Some(next) => {
                if operation.needs_key() {
                    "API key saved."
                } else {
                    "API key removed from this profile."
                }
            }
            Some(_) => {
                self.uncertain();
                return None;
            }
            None => "The change was declined. Review the current keys before trying again.",
        };
        let read = self.refresh(now, Some(message));
        self.refresh_models = receipt.revision.is_some();
        self.key_return = Some(provider);
        Some(read)
    }
}
