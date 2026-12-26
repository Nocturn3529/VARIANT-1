use super::schema::Kind;
use super::{
    Action, Duration, Instant, Panel, Policy, Request, Snapshot, Value, Zeroizing, hex, json,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    SetToken,
    ClearToken,
    Access,
}

pub struct Offer {
    pub adapter: String,
    pub operation: Operation,
    pub configured: bool,
    guard: Zeroizing<String>,
}

impl Offer {
    pub fn label(&self) -> &'static str {
        match self.operation {
            Operation::Access => "Edit sender rules",
            Operation::SetToken if self.configured => "Replace token",
            Operation::SetToken => "Add token",
            Operation::ClearToken => "Clear token",
        }
    }
}

#[derive(Serialize)]
struct Rules {
    allowed_users: Vec<String>,
    allowed_conversations: Vec<String>,
    prefix: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mention_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    poll_timeout: Option<u64>,
}

pub struct Form {
    pub index: usize,
    pub token: Zeroizing<String>,
    pub users: String,
    pub rooms: String,
    pub prefix: String,
    pub mentions: bool,
    pub poll: Option<u64>,
    initial_poll: Option<u64>,
    pub reviewed: bool,
}

pub struct Controls {
    pub offers: Vec<Offer>,
    pub form: Option<Form>,
}

pub(super) struct Receipt {
    adapter: String,
    operation: Operation,
    configured: bool,
    rules: Option<Rules>,
}

fn ids(list: &str, telegram: bool, rooms: bool) -> Option<Vec<String>> {
    if list.is_empty() {
        return Some(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut out = vec![];
    for item in list.trim().split([',', '\n']) {
        let s = item.trim();
        let valid = if telegram {
            s.parse::<i64>()
                .is_ok_and(|n| n != 0 && (rooms || n > 0) && n.to_string() == s)
        } else {
            s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s)
        };
        if !valid || !seen.insert(s) || seen.len() > 128 {
            return None;
        }
        out.push(s.to_owned());
    }
    Some(out)
}

fn lines(set: &HashSet<String>) -> String {
    let mut values: Vec<_> = set.iter().cloned().collect();
    values.sort_unstable();
    values.join("\n")
}

impl Form {
    fn rules(&self, telegram: bool) -> Option<Rules> {
        let prefix = &self.prefix;
        (prefix.len() <= 128
            && prefix.trim() == prefix
            && prefix.chars().all(super::snapshot::visible))
        .then_some(())?;
        if self
            .poll
            .is_some_and(|n| !telegram || self.initial_poll.is_none() || !(5..=50).contains(&n))
            || self.poll.is_none() && self.initial_poll.is_some()
        {
            return None;
        }
        Some(Rules {
            poll_timeout: self.poll.filter(|_| self.poll != self.initial_poll),
            allowed_users: ids(&self.users, telegram, false)?,
            allowed_conversations: ids(&self.rooms, telegram, true)?,
            prefix: prefix.clone(),
            mention_only: (!telegram).then_some(self.mentions),
        })
    }

    pub fn ready(&self, offer: &Offer) -> bool {
        match offer.operation {
            Operation::SetToken => {
                (1..=4096).contains(&self.token.len())
                    && self
                        .token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            }
            Operation::ClearToken => offer.configured && self.token.is_empty(),
            Operation::Access => {
                self.token.is_empty() && self.rules(offer.adapter == "telegram").is_some()
            }
        }
    }
}

fn inactive(policy: &Policy, configured: bool) -> bool {
    !policy.enabled && policy.idle && policy.direct_token == Some(configured)
}

impl Controls {
    pub(super) fn parse(msg: &Value, data: &Snapshot) -> Option<(Self, Duration)> {
        let v = &msg["setup_review"];
        if v.as_object()?.len() != 4
            || v["schema"] != "variant1.messaging-setup.v1"
            || v["activation"] != "separate"
        {
            return None;
        }
        let ms = v["remaining_ms"].as_u64()?;
        let changes = v["changes"].as_array()?;
        if !(1..=120000).contains(&ms) || changes.len() > 6 {
            return None;
        }
        let mut seen = HashSet::new();
        let mut guards = HashSet::from([msg["pairing_guard"].as_str()?]);
        for change in msg["policy_review"]["changes"]
            .as_array()
            .into_iter()
            .flatten()
        {
            guards.insert(change["guard"].as_str()?);
        }
        let mut offers = vec![];
        for row in changes {
            let id = row["adapter"].as_str()?;
            let action = Operation::deserialize(&row["operation"]).ok()?;
            let guard = row["guard"].as_str()?;
            let configured = row["configured"].as_bool()?;
            let policy = data.policies.get(id)?;
            if !matches!(id, "telegram" | "discord")
                || row.as_object()?.len() != 4
                || !inactive(policy, configured)
                || (action == Operation::ClearToken && !configured)
                || !hex(guard, 64)
                || !guards.insert(guard)
                || !seen.insert((id, action))
            {
                return None;
            }
            if action == Operation::Access
                && (policy.prefix.is_none()
                    || policy
                        .users
                        .iter()
                        .chain(&policy.rooms)
                        .any(|item| item.contains(',')))
            {
                continue;
            }
            offers.push(Offer {
                adapter: id.into(),
                operation: action,
                configured,
                guard: Zeroizing::new(guard.to_owned()),
            });
        }
        Some((Self { offers, form: None }, Duration::from_millis(ms)))
    }

    pub(super) fn begin(&mut self, index: usize, data: &Snapshot) -> Option<()> {
        let offer = self.offers.get(index)?;
        let row = data.policies.get(&offer.adapter)?;
        if !inactive(row, offer.configured) {
            return None;
        }
        let poll = row
            .schema
            .as_ref()
            .and_then(|schema| schema.get(Kind::Poll))
            .filter(|_| offer.adapter == "telegram")
            .map(|_| {
                row.poll_timeout
                    .filter(|n| *n != 0)
                    .unwrap_or(25)
                    .clamp(5, 50) as u64
            });
        self.form = Some(Form {
            poll,
            initial_poll: poll,
            index,
            token: Zeroizing::default(),
            users: lines(&row.users),
            rooms: lines(&row.rooms),
            prefix: row.prefix.clone().unwrap_or_default(),
            mentions: row.mentions,
            reviewed: offer.operation == Operation::ClearToken,
        });
        Some(())
    }

    fn request(&mut self, now: Instant) -> Option<(Request, Value)> {
        let form = self.form.as_mut()?;
        let offer = self.offers.get(form.index)?;
        if !form.reviewed || !form.ready(offer) {
            return None;
        }
        let rules = if offer.operation == Operation::Access {
            Some(form.rules(offer.adapter == "telegram")?)
        } else {
            None
        };
        let mut cmd = json!({"type":"messaging:setup:save","confirmed":true,"expected_setup_guard":offer.guard.as_str(),
                 "adapter":offer.adapter,"operation":offer.operation,"configured":offer.configured});
        let configured = match offer.operation {
            Operation::Access => {
                cmd["access"] = json!(&rules);
                offer.configured
            }
            Operation::SetToken => {
                cmd["value"] = Value::String(std::mem::take(&mut *form.token));
                true
            }
            Operation::ClearToken => false,
        };
        let receipt = Receipt {
            adapter: offer.adapter.clone(),
            operation: offer.operation,
            configured,
            rules,
        };
        let request = Request::new(now, Some(super::Receipt::Setup(receipt)));
        cmd["client_request_id"] = request.id.as_str().into();
        Some((request, cmd))
    }
}

impl Panel {
    pub(super) fn edit_setup(&mut self, action: Action, now: Instant) -> Option<Value> {
        if !self.editable() {
            return None;
        }
        let setup = self.setup.as_mut()?;
        let form = setup.form.as_mut()?;
        match action {
            Action::ReviewSetup if !form.reviewed && form.ready(setup.offers.get(form.index)?) => {
                form.reviewed = true;
                self.changed();
            }
            Action::Confirm => {
                let (pending, cmd) = setup.request(now)?;
                self.clear("");
                self.pending = Some(pending);
                return Some(cmd);
            }
            Action::Cancel => {
                setup.form = None;
                self.changed();
            }
            _ => (),
        }
        None
    }
}

impl Receipt {
    pub(super) fn confirmed(&self, msg: &Value, data: &Snapshot) -> bool {
        let Some(row) = data.policies.get(&self.adapter) else {
            return false;
        };
        let same = |items: &[String], actual: &HashSet<String>| {
            items.len() == actual.len() && items.iter().all(|i| actual.contains(i))
        };
        [
            "pairing_guard",
            "setup_review",
            "policy_review",
            "policy_saved",
        ]
        .iter()
        .all(|k| msg.get(k).is_none())
            && inactive(row, self.configured)
            && msg["setup_saved"]
                == json!({"adapter":self.adapter,"operation":self.operation,"configured":self.configured})
            && self.rules.as_ref().is_none_or(|rules| {
                rules
                    .poll_timeout
                    .is_none_or(|seconds| row.poll_timeout == Some(seconds as i64))
                    && same(&rules.allowed_users, &row.users)
                    && same(&rules.allowed_conversations, &row.rooms)
                    && row.prefix.as_ref() == Some(&rules.prefix)
                    && rules.mention_only.is_none_or(|v| v == row.mentions)
            })
    }
}
