use super::Decision;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, PartialEq, Eq)]
pub struct Pair {
    pub platform: String,
    pub user: String,
    pub name: String,
    pub room: String,
    pub request: Option<String>,
}

pub struct Policy {
    pub schema: Option<super::schema::Schema>,
    pub poll_timeout: Option<i64>,
    pub enabled: bool,
    pub connected: bool,
    pub configured: Option<bool>,
    pub idle: bool,
    pub ready: bool,
    pub direct_token: Option<bool>,
    pub prefix: Option<String>,
    pub all: bool,
    pub rooms: HashSet<String>,
    pub mentions: bool,
    pub users: HashSet<String>,
}

pub struct Snapshot {
    pub enabled: bool,
    pub pending: Vec<Pair>,
    pub paired: Vec<Pair>,
    pub policies: BTreeMap<String, Policy>,
}

fn platform(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    })
}

pub(super) fn visible(c: char) -> bool {
    !c.is_control()
        && !matches!(c,'\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
}

fn identity(s: &str) -> bool {
    !s.is_empty() && s == s.trim() && s.len() <= 512 && s.chars().all(visible)
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| identity(s))
}

fn label(value: &Value) -> String {
    value
        .as_str()
        .filter(|s| s.len() <= 512 && s.chars().all(visible))
        .unwrap_or_default()
        .to_owned()
}

fn members(config: &Value, key: &str) -> Option<HashSet<String>> {
    let Some(list) = config.get(key) else {
        return Some(HashSet::new());
    };
    list.as_array()?
        .iter()
        .map(|v| {
            if v.is_i64() || v.is_u64() {
                Some(v.to_string())
            } else {
                identifier(v).map(str::to_owned)
            }
        })
        .collect()
}

fn flag(config: &Value, key: &str) -> Option<bool> {
    config.get(key).map_or(Some(false), Value::as_bool)
}

impl Policy {
    fn read(row: &Value) -> Option<Self> {
        let config = &row["config"];
        config.as_object()?;
        let idle = row["running"] == false && row["connected"] == false;
        let configured = row["configured"].as_bool();
        let prefix = match config.get("prefix") {
            None => Some(String::new()),
            Some(raw) => raw
                .as_str()
                .filter(|s| s.len() <= 4096 && s.chars().all(visible))
                .map(String::from),
        };
        Some(Self {
            schema: row
                .get("setup_schema")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            poll_timeout: config["poll_timeout"].as_i64(),
            enabled: flag(config, "enabled")?,
            connected: row["connected"].as_bool()?,
            configured,
            direct_token: row["credential_configured"].as_bool().filter(|_| {
                row["credential_required"] == true
                    && row.get("extension").is_none_or(|v| v == false)
            }),
            idle,
            ready: idle
                && configured == Some(true)
                && row["credential_required"] == true
                && row["credential_configured"] == true
                && row.get("extension").is_none_or(|v| v == false)
                && matches!(row["id"].as_str(), Some("telegram" | "discord"))
                && prefix.is_some(),
            prefix,
            all: flag(config, "allow_all")?,
            rooms: members(config, "allowed_conversations")?,
            mentions: flag(config, "mention_only")?,
            users: members(config, "allowed_users")?,
        })
    }

    pub fn access(&self, user: &str) -> &'static str {
        if self.all {
            "All users are allowed."
        } else if self.users.contains(user) {
            "The user is also on the allowlist."
        } else if self.users.is_empty() && !self.rooms.is_empty() {
            "The listed conversations allow all users."
        } else {
            "The user has no separate allow rule here."
        }
    }
}

impl Snapshot {
    pub fn policy_rows(&self) -> Vec<(&String, &Policy)> {
        let mut rows: Vec<_> = self.policies.iter().collect();
        rows.sort_by_key(|(_, row)| {
            !row.enabled
                && !row.connected
                && !row.all
                && row.users.is_empty()
                && row.rooms.is_empty()
        });
        rows
    }

    pub fn read(msg: &Value) -> Option<Self> {
        if msg["type"] != "messaging:gateway" || msg["config_error"] != "" {
            return None;
        }
        let mut policies = BTreeMap::new();
        for row in msg["adapters"].as_array()? {
            let key = platform(&row["id"])?;
            if policies.insert(key.into(), Policy::read(row)?).is_some() {
                return None;
            }
        }
        let mut people = HashSet::new();
        let mut requests = HashSet::new();
        let mut rows = |key: &str, pending: bool| -> Option<Vec<Pair>> {
            let mut pairs = Vec::new();
            for row in msg["pairing"][key].as_array()? {
                let platform = platform(&row["platform"])?;
                let user = identifier(&row["user_id"])?;
                if !people.insert((platform, user)) {
                    return None;
                }
                let request = if pending {
                    let id = identifier(&row["request_id"])?;
                    if !requests.insert((platform, id)) {
                        return None;
                    }
                    Some(id.into())
                } else {
                    if row.get("request_id").is_some() {
                        return None;
                    }
                    None
                };
                let room = match row.get("conversation_id") {
                    None | Some(Value::Null) => String::new(),
                    Some(r) if r == "" => String::new(),
                    Some(r) => identifier(r)?.to_owned(),
                };
                pairs.push(Pair {
                    platform: platform.into(),
                    user: user.into(),
                    name: label(&row["user_name"]),
                    room,
                    request,
                });
            }
            Some(pairs)
        };
        Some(Self {
            enabled: msg["enabled"].as_bool()?,
            pending: rows("pending", true)?,
            paired: rows("approved", false)?,
            policies,
        })
    }

    pub fn confirms(&self, decision: Decision, original: &Pair) -> bool {
        let same = |p: &Pair| p.platform == original.platform && p.user == original.user;
        if self
            .pending
            .iter()
            .any(|p| same(p) || p.platform == original.platform && p.request == original.request)
        {
            return false;
        }
        let paired = self.paired.iter().find(|p| same(p));
        match decision {
            Decision::Approve => {
                paired.is_some_and(|p| p.room == original.room && p.name == original.name)
            }
            Decision::Deny | Decision::Revoke => paired.is_none(),
        }
    }
}
