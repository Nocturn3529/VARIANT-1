use super::{Duration, Panel, Snapshot, Value, Zeroizing, hex, json};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Enabled,
    AllowAll,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub adapter: String,
    pub field: Field,
    pub previous: bool,
    pub value: bool,
}

impl Change {
    fn current(&self, data: &Snapshot) -> Option<bool> {
        if self.adapter.is_empty() {
            return (self.field == Field::Enabled).then_some(data.enabled);
        }
        let row = data.policies.get(&self.adapter)?;
        Some(match self.field {
            Field::Enabled => row.enabled,
            Field::AllowAll => row.all,
        })
    }
    fn offered(&self, data: &Snapshot) -> bool {
        if self.previous == self.value || self.current(data) != Some(self.previous) {
            return false;
        }
        if !self.value {
            return true;
        }
        if self.adapter.is_empty() {
            return data.policies.values().all(|row| !row.enabled || row.ready);
        }
        let row = &data.policies[&self.adapter];
        row.ready && (self.field == Field::Enabled || !row.enabled)
    }
    pub(super) fn confirmed(&self, msg: &Value, data: &Snapshot) -> bool {
        self.current(data) == Some(self.value)
            && msg.get("pairing_guard").is_none()
            && msg.get("policy_review").is_none()
            && msg.get("setup_review").is_none()
            && msg.get("setup_saved").is_none()
            && msg["policy_saved"] == json!(self)
    }
    pub fn label(&self) -> &'static str {
        match (self.field, self.adapter.is_empty(), self.value) {
            (Field::Enabled, true, true) => "Enable gateway",
            (Field::Enabled, true, false) => "Disable gateway",
            (Field::Enabled, false, true) => "Enable adapter",
            (Field::Enabled, false, false) => "Disable adapter",
            (Field::AllowAll, _, true) => "Allow all users",
            (Field::AllowAll, _, false) => "Turn off allow all",
        }
    }
}

pub(super) struct Offer {
    pub(super) change: Change,
    guard: Zeroizing<String>,
}

impl Offer {
    pub(super) fn request(&self, id: &str) -> Value {
        let change = &self.change;
        json!({"type":"messaging:policy:set","client_request_id":id,"confirmed":true,
            "expected_policy_guard":self.guard.as_str(),"adapter":change.adapter,"field":change.field,
            "previous":change.previous,"value":change.value})
    }
}

pub(super) fn offers(msg: &Value, data: &Snapshot) -> Option<(Vec<Offer>, Duration)> {
    let review = &msg["policy_review"];
    if review["schema"] != "variant1.messaging-policy.v1"
        || review["activation"] != "separate"
        || review.as_object()?.len() != 4
    {
        return None;
    }
    let ms = review["remaining_ms"].as_u64()?;
    let list = review["changes"].as_array()?;
    if !(1..=120000).contains(&ms) || list.len() > data.policies.len() * 2 + 1 {
        return None;
    }
    let mut seen = HashSet::new();
    let mut guards = HashSet::from([msg["pairing_guard"].as_str()?]);
    let mut offers = Vec::new();
    for item in list {
        let guard = item["guard"].as_str()?;
        if !hex(guard, 64) || !guards.insert(guard) {
            return None;
        }
        if item.as_object()?.len() != 5 {
            return None;
        }
        let change = Change {
            adapter: item["adapter"].as_str()?.to_owned(),
            field: Field::deserialize(&item["field"]).ok()?,
            previous: item["previous"].as_bool()?,
            value: item["value"].as_bool()?,
        };
        if !change.offered(data) || !seen.insert((change.adapter.clone(), change.field)) {
            return None;
        }
        offers.push(Offer {
            change,
            guard: Zeroizing::new(guard.into()),
        });
    }
    Some((offers, Duration::from_millis(ms)))
}

impl Panel {
    pub fn changes(&self) -> impl Iterator<Item = (usize, &Change)> {
        self.offers.iter().enumerate().map(|(i, o)| (i, &o.change))
    }
    pub fn policy_review(&self) -> Option<&Change> {
        Some(&self.offers.get(self.selected_policy?)?.change)
    }
}
