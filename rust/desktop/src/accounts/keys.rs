use super::{Accounts, Stage, key_catalog::PROVIDERS, nonce};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const KEY_LIMIT: usize = 16 * 1024;
pub(super) const GO: &str = "opencode-go";
pub(super) enum Destination {
    Manage(&'static str),
    // A successful save must be read back at its exact new revision. A
    // shortcut from the picker always starts with a fresh settings read.
    OfferGo { saved: Option<u64> },
}
pub(crate) const LABELS: [&str; 7] = [
    "Personal",
    "Work",
    "Development",
    "Testing",
    "Production",
    "Research",
    "Backup",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strategy {
    Priority,
    Rotate,
}

impl Strategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Priority => "Priority",
            Self::Rotate => "Round robin",
        }
    }
    pub fn other(self) -> Self {
        match self {
            Self::Priority => Self::Rotate,
            Self::Rotate => Self::Priority,
        }
    }
    fn wire(self) -> &'static str {
        match self {
            Self::Priority => "priority",
            Self::Rotate => "round_robin",
        }
    }
    fn parse(row: &Value, pooled: &Value) -> Option<Self> {
        if row["api_key_review"]["pool_controls"] != true {
            return None;
        }
        let strategy = row.get("credential_strategy").unwrap_or(pooled);
        if !pooled.is_null() && pooled != strategy {
            return None;
        }
        match strategy.as_str()? {
            "priority" => Some(Self::Priority),
            "round_robin" => Some(Self::Rotate),
            _ => None,
        }
    }
}

fn valid_nickname(s: &str) -> bool {
    let lower = s.to_lowercase();
    !s.is_empty()
        && s.trim() == s
        && s.chars().count() <= 80
        && s.chars()
            .all(|c| c.is_alphanumeric() || " ._()+-".contains(c))
        && s.split_whitespace().all(|word| word.chars().count() <= 32)
        && !["sk-", "sk_", "bearer ", "ghp_", "xai-", "aiza"]
            .iter()
            .any(|prefix| lower.contains(prefix))
}

pub(super) fn valid_key(key: &str) -> bool {
    (1..=KEY_LIMIT).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic() && b != b',')
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub id: String,
    pub status: &'static str,
    pub priority: i64,
    pub enabled: bool,
    pub label: Option<&'static str>,
    pub nickname: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    pub base: &'static str,
    pub items: Vec<Item>,
    pub strategy: Option<Strategy>,
    pub custom_nickname: bool,
    pub single_key_strategy: bool,
    pub xai_key_only: bool,
    pub list_go: bool,
    pub repair_go: bool,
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
    let xai_key_only = offer["xai_key_only"] == true;
    if rows.next().is_some()
        || row["origin"] != "builtin"
        || row["custom"] != false
        || row["auth_style"] != "api_key"
        || methods.as_slice() != ["api_key"]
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
            && (oauth["stored"] != false || oauth["connected"] != false))
        || (id != "xai" && (offer.get("xai_key_only").is_some() || oauth.get("policy").is_some()))
    {
        return None;
    }
    // Removing an old sign-in must never make a saved key start spending.
    // In this mode only a fresh, explicitly reviewed key can enable API use.
    if id == "xai"
        && (oauth
            .get("key_after_disconnect")
            .is_some_and(|v| v != false)
            || (xai_key_only
                && (oauth["policy"] != "subscription_only"
                    || row["configured"] != false
                    || row["api_key_configured"] != false))
            || (!xai_key_only && oauth["policy"] != "api_key_only"))
    {
        return None;
    }
    let custom_nickname = !xai_key_only && offer["custom_nickname"] == true;
    let strategy = if xai_key_only {
        None
    } else {
        Strategy::parse(row, &config["credential_strategy_by_provider"][id])
    };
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
        let enabled = item["enabled"].as_bool()?;
        // A key saved against a previous gateway must not be sent to the
        // current Go gateway until the user has reviewed a replacement.
        let invalid_go = id == GO && (item["base_url"] != base || status == "Invalid");
        items.push(Item {
            id: reference.to_owned(),
            status: if invalid_go {
                "Invalid"
            } else if enabled {
                status
            } else {
                "Disabled"
            },
            priority: item["priority"].as_i64()?,
            enabled,
            nickname: item["reviewed_nickname"]
                .as_str()
                .filter(|s| custom_nickname && strategy.is_some() && valid_nickname(s))
                .map(str::to_owned),
            label: strategy.and_then(|_| {
                LABELS
                    .into_iter()
                    .find(|label| item["local_label"] == *label)
            }),
        });
    }
    if strategy.is_some() {
        items.sort_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
    }
    let repair_go = id == GO && items.iter().any(|k| k.status == "Invalid");
    Some(Profile {
        repair_go,
        list_go: id == GO
            && !repair_go
            && row["api_key_configured"] == true
            && row["configured"] == true
            && items.iter().any(|k| k.enabled && k.status == "Ready"),
        strategy: if repair_go { None } else { strategy },
        custom_nickname,
        single_key_strategy: !xai_key_only && offer["single_key_strategy"] == true,
        xai_key_only,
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
    Enable,
    Priority,
    Strategy,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Add => "add",
            Self::Clear => "clear",
            Self::Remove => "remove",
            Self::Enable => "enable",
            Self::Priority => "priority",
            Self::Strategy => "strategy",
        }
    }

    pub fn needs_key(self) -> bool {
        matches!(self, Self::Set | Self::Add)
    }

    fn permits(self, profile: &Profile, selected: Option<&str>) -> bool {
        if (profile.xai_key_only || profile.repair_go)
            && !matches!(self, Self::Set | Self::Clear | Self::Remove)
        {
            return false;
        }
        let count = profile.items.len();
        match self {
            Self::Set => count <= 1 && selected.is_none(),
            Self::Add => count > 0 && selected.is_none(),
            Self::Clear => count == 1 && selected.is_none(),
            Self::Strategy => {
                (count > 1 || count == 1 && profile.single_key_strategy)
                    && profile.strategy.is_some()
                    && selected.is_none()
            }
            Self::Enable | Self::Priority => {
                profile.strategy.is_some()
                    && profile
                        .items
                        .iter()
                        .any(|item| Some(item.id.as_str()) == selected)
            }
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
    pub focus_key: bool,
    pub paste_error: Option<&'static str>,
    pub label: Option<&'static str>,
    pub nickname: String,
    pub priority: i64,
    pub(super) expires: Instant,
}

impl Review {
    pub fn item(&self) -> Option<&Item> {
        let id = self.selected.as_deref()?;
        self.original.items.iter().find(|row| row.id == id)
    }

    pub fn ready(&self) -> bool {
        if !self
            .operation
            .permits(&self.original, self.selected.as_deref())
        {
            return false;
        }
        if self.operation.needs_key() {
            self.paste_error.is_none()
                && valid_key(&self.key)
                && (self.nickname.is_empty()
                    || (self.original.custom_nickname
                        && self.original.strategy.is_some()
                        && self.label.is_none()
                        && valid_nickname(&self.nickname)
                        && !self.nickname.contains(self.key.as_str())))
                && self.label.is_none_or(|label| {
                    self.original.strategy.is_some()
                        && LABELS.contains(&label)
                        && !label.contains(self.key.as_str())
                })
        } else {
            self.key.is_empty()
                && self.nickname.is_empty()
                && self.label.is_none()
                && (self.operation != Operation::Priority
                    || ((-10000..=10000).contains(&self.priority)
                        && self.item().is_some_and(|row| row.priority != self.priority)))
        }
    }
}

pub(super) struct Receipt {
    provider: &'static str,
    operation: Operation,
    revision: Option<u64>,
    applied: Option<Value>,
}

// Compare only the reviewed public fields. Never retain a command containing a key.
fn change_fields(op: Operation, msg: &Value) -> Option<Value> {
    match op {
        Operation::Priority => Some(json!([
            msg["credential_id"].as_str()?,
            msg["priority"].as_i64()?
        ])),
        Operation::Enable => Some(json!([
            msg["credential_id"].as_str()?,
            msg["enabled"].as_bool()?
        ])),
        Operation::Strategy => Some(msg["strategy"].as_str()?.into()),
        _ => None,
    }
}

impl Receipt {
    pub fn parse(frame: &Value) -> Option<Self> {
        let provider = PROVIDERS.iter().find(|v| frame["provider"] == v.0)?.0;
        let operation = [
            Operation::Set,
            Operation::Add,
            Operation::Clear,
            Operation::Remove,
            Operation::Enable,
            Operation::Priority,
            Operation::Strategy,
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
            applied: change_fields(operation, frame),
            revision,
        })
    }
}

impl Accounts {
    pub fn open_go(now: Instant) -> (Self, Value) {
        let (mut panel, read) = Self::open(now);
        panel.key_return = Some(Destination::OfferGo { saved: None });
        (panel, read)
    }

    pub(super) fn resume_keys(&mut self, now: Instant) {
        self.stage = Stage::Ready;
        match self.key_return.take() {
            Some(Destination::Manage(id)) if self.keys.iter().any(|p| p.id == id) => {
                self.stage = Stage::ManageKeys(id);
            }
            Some(Destination::OfferGo { saved }) => {
                let Some(row) = self.keys.iter().find(|p| p.id == GO) else {
                    self.notice = Some(
                        "OpenCode Go is unavailable. Check Model providers under Credential access.",
                    );
                    return;
                };
                self.stage = Stage::ManageKeys(GO);
                if saved.is_some_and(|revision| revision != row.revision) {
                    self.notice =
                        Some("Go keys changed. Check the current keys before listing models.");
                } else if row.list_go {
                    self.review_go(now);
                    if saved.is_some() {
                        self.notice = Some("Go key saved. List models to see them in the picker.");
                    }
                } else if !row.repair_go {
                    self.notice = Some("Listing models requires an enabled, ready Go key.");
                }
            }
            _ => {}
        }
    }

    pub fn review_go(&mut self, now: Instant) {
        if matches!(self.stage, Stage::ManageKeys(GO))
            && let Some(profile) = self.keys.iter().find(|p| p.id == GO && p.list_go)
        {
            self.notice = None;
            self.stage = Stage::ReviewGo {
                original: Box::new(profile.clone()),
                expires: now + Duration::from_secs(120),
            };
        }
    }

    pub fn list_go(&mut self, now: Instant) -> Option<Value> {
        let Stage::ReviewGo { original, expires } = &self.stage else {
            return None;
        };
        if now >= *expires
            || !original.list_go
            || original.id != GO
            || !self.keys.contains(original)
        {
            return Some(self.refresh(
                now,
                Some("Go keys changed or review expired. Check your keys again."),
            ));
        }
        let id = nonce();
        let cmd = json!({"type":"cloud:provider:check","request_id":id,"provider":GO,
            "expected_guard":original.guard,"expected_revision":original.revision});
        self.stage = Stage::ListingGo {
            id,
            deadline: now + Duration::from_secs(30),
        };
        Some(cmd)
    }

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
            label: None,
            nickname: String::new(),
            priority: row
                .items
                .iter()
                .find(|item| selected.as_deref() == Some(&item.id))
                .map_or(0, |item| item.priority),
            selected,
            key: Zeroizing::new(String::new()),
            focus_key: true,
            paste_error: None,
            expires: now + Duration::from_secs(120),
        }));
    }

    pub fn refresh_keys(&mut self, now: Instant) -> Option<Value> {
        let Stage::ManageKeys(id) = self.stage else {
            return None;
        };
        let read = self.refresh(now, None);
        self.key_return = Some(Destination::Manage(id));
        Some(read)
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
            if row.xai_key_only {
                command["key_mode_confirmed"] = true.into();
            }
            if !review.nickname.is_empty() {
                command["nickname"] = review.nickname.clone().into();
            } else if let Some(label) = review.label {
                command["local_label"] = label.into();
            }
            command["key"] = std::mem::take(&mut *review.key).into();
        } else if operation == Operation::Strategy {
            command["strategy"] = row.strategy?.other().wire().into();
            if row.items.len() == 1 {
                command["single_key"] = true.into();
            }
        } else if let Some(reference) = &review.selected {
            command["credential_id"] = reference.clone().into();
            match operation {
                Operation::Enable => command["enabled"] = (!review.item()?.enabled).into(),
                Operation::Priority => command["priority"] = review.priority.into(),
                _ => (),
            }
        }
        self.stage = Stage::SavingKey {
            id,
            provider: row.id,
            expected: change_fields(operation, &command),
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
            ref expected,
            ..
        } = self.stage
        else {
            return None;
        };
        if receipt.provider != provider || receipt.operation != operation {
            return None;
        }
        let message = match receipt.revision {
            Some(next)
                if revision.checked_add(1) == Some(next)
                    && receipt.applied.as_ref() == expected.as_ref() =>
            {
                if expected.is_some() {
                    "Key settings saved."
                } else if operation.needs_key() {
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
        let offer_go = provider == GO
            && receipt.revision.is_some()
            && (operation.needs_key()
                || (operation == Operation::Enable
                    && expected.as_ref().is_some_and(|fields| fields[1] == true)));
        let read = self.refresh(now, Some(message));
        self.refresh_models = receipt.revision.is_some();
        self.key_return = Some(if offer_go {
            Destination::OfferGo {
                saved: receipt.revision,
            }
        } else {
            Destination::Manage(provider)
        });
        Some(read)
    }
}
