use super::*;
use crate::deck::provider_recovery::label;
use crate::local_models::hex;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const LIFETIME: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Chain {
    #[default]
    Backups,
    Json,
    Prose,
    Vision,
}

impl Chain {
    pub const ALL: [Self; 4] = [Self::Backups, Self::Json, Self::Prose, Self::Vision];

    pub fn name(self) -> &'static str {
        match self {
            Self::Backups => "Backup models",
            Self::Json => "Internal JSON",
            Self::Prose => "Internal prose",
            Self::Vision => "Vision",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Backups => "fallback_routes",
            Self::Json => "internal_json",
            Self::Prose => "internal_prose",
            Self::Vision => "vision",
        }
    }

    pub fn rows(self, config: &Value) -> Option<&[Value]> {
        let parent = if self == Self::Backups {
            config
        } else {
            &config["auxiliary_routes"]
        };
        parent.get(self.key())?.as_array().map(Vec::as_slice)
    }
}

fn valid_label(v: &Value, limit: usize) -> Option<&str> {
    label(v,limit).filter(|s| !s.contains("[credential redacted]") && !s.chars().any(|c| matches!(c,
        '\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')))
}

fn same_model(a: &Value, b: &Value) -> bool {
    ["mode", "provider", "model"].iter().all(|&k| a[k] == b[k])
}

fn same_policy(a: &Value, b: &Value) -> bool {
    a["max_wait_seconds"].as_f64() == b["max_wait_seconds"].as_f64()
        && [
            "enabled",
            "max_attempts",
            "fallback_routes",
            "auxiliary_routes",
        ]
        .iter()
        .all(|&k| a[k] == b[k])
}

fn checked_choices(result: &Value) -> Option<Vec<Value>> {
    let choices = result["choices"].as_array().filter(|v| v.len() <= 2048)?;
    let mut seen = HashSet::new();
    for choice in choices {
        let provider = valid_label(&choice["provider"], 200)?;
        let model = valid_label(&choice["model"], 512)?;
        let efforts = choice["reasoning_efforts"].as_array()?;
        let mut unique = HashSet::new();
        if choice.as_object()?.len() != 5
            || choice["mode"] != "cloud"
            || !choice["reasoning_toggle"].is_boolean()
            || !seen.insert((provider, model))
            || efforts.len() > 16
            || !efforts
                .iter()
                .all(|v| valid_label(v, 32).is_some_and(|s| unique.insert(s)))
        {
            return None;
        }
    }
    Some(choices.clone())
}

fn supports(choice: &Value, row: &Value) -> bool {
    same_model(choice, row)
        && row.get("reasoning_effort").is_none_or(|v| {
            choice["reasoning_efforts"]
                .as_array()
                .is_some_and(|a| a.contains(v))
        })
        && (row.get("reasoning_enabled").is_none() || choice["reasoning_toggle"] == true)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reasoning {
    #[default]
    Inherit,
    Toggle(bool),
    Effort(usize),
}

pub(super) struct Draft {
    edit_id: String,
    revision: String,
    start: Instant,
    before: Value,
    current: Value,
    pub choices: Vec<Value>,
    pub providers: Vec<String>,
    pub manual_provider: String,
    pub manual_model: String,
    pub truncated: bool,
    pub chain: Chain,
    pub search: String,
    pub page: usize,
    pub selected: Option<usize>,
    pub reasoning: Reasoning,
    pub wait: String,
    pub reviewing: Option<Value>,
}

impl Draft {
    pub fn read(result: &Value, start: Instant) -> Option<Self> {
        Policy::parse(result)?;
        let id = result["edit_id"].as_str()?;
        let mut providers = Vec::new();
        if let Some(raw) = result.get("explicit_providers") {
            let list = raw.as_array().filter(|list| list.len() <= 256)?;
            for value in list {
                let name = valid_label(value, 200)?;
                if !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
                    || providers.iter().any(|s| s == name)
                {
                    return None;
                }
                providers.push(name.to_owned());
            }
        }
        if result.as_object()?.len() != 9 + usize::from(result.get("explicit_providers").is_some())
            || !hex(id, 32)
            || result["valid_ms"].as_u64() != Some(300000)
            || result["python_reapproval_required"] != true
        {
            return None;
        }
        let config = &result["config"];
        for chain in Chain::ALL {
            for row in chain.rows(config).unwrap_or_default() {
                valid_label(&row["provider"], 200)?;
                valid_label(&row["model"], 512)?;
                if let Some(effort) = row.get("reasoning_effort") {
                    valid_label(effort, 32)?;
                }
            }
        }
        Some(Self {
            edit_id: id.into(),
            revision: result["revision"].as_str()?.into(),
            start,
            before: config.clone(),
            current: config.clone(),
            wait: config["max_wait_seconds"].to_string(),
            choices: checked_choices(result)?,
            manual_provider: String::new(),
            manual_model: String::new(),
            providers,
            truncated: result["choices_truncated"].as_bool()?,
            chain: Chain::Backups,
            search: String::new(),
            page: 0,
            selected: None,
            reasoning: Reasoning::Inherit,
            reviewing: None,
        })
    }

    pub fn current(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) < LIFETIME
    }

    pub fn enabled(&self) -> bool {
        self.current["enabled"] == true
    }

    pub fn attempts(&self) -> u64 {
        self.current["max_attempts"].as_u64().unwrap_or_default()
    }

    pub fn limits(&mut self, enabled: bool, attempts: u64) {
        self.current["enabled"] = enabled.into();
        self.current["max_attempts"] = attempts.into();
    }

    pub fn rows(&self) -> &[Value] {
        self.chain.rows(&self.current).unwrap_or_default()
    }

    fn replace(&mut self, rows: Vec<Value>) {
        let key = self.chain.key();
        if self.chain == Chain::Backups {
            self.current[key] = Value::Array(rows);
        } else if rows.is_empty() && self.chain.rows(&self.before).is_none() {
            if let Some(obj) = self.current["auxiliary_routes"].as_object_mut() {
                obj.remove(key);
            }
        } else {
            self.current["auxiliary_routes"][key] = Value::Array(rows);
        }
    }

    pub fn change(&mut self, index: usize, destination: Option<usize>) {
        let mut rows = self.rows().to_vec();
        if index >= rows.len() || destination.is_some_and(|to| to >= rows.len()) {
            return;
        }
        let item = rows.remove(index);
        if let Some(to) = destination {
            rows.insert(to, item);
        }
        self.replace(rows);
    }

    pub fn listed(&self, row: &Value) -> bool {
        self.choices.iter().any(|v| supports(v, row))
    }

    fn explicit(&self, row: &Value) -> bool {
        let Some(id) = row["provider"].as_str() else {
            return false;
        };
        let Some(model) = valid_label(&row["model"], 512) else {
            return false;
        };
        row.as_object().is_some_and(|o| o.len() == 3)
            && self.providers.iter().any(|s| s == id)
            && row["mode"] == if id == "local" { "local" } else { "cloud" }
            && !model.starts_with('/')
            && !model.contains('\\')
            && model.split('/').all(|s| !matches!(s, "." | ".." | ""))
    }
    pub fn manual_candidate(&self) -> Option<Value> {
        let row = json!({"mode":if self.manual_provider=="local"{"local"}else{"cloud"},"provider":self.manual_provider,"model":self.manual_model});
        (self.rows().len() < 4
            && self.explicit(&row)
            && !self.rows().iter().any(|v| same_model(&row, v)))
        .then_some(row)
    }
    pub fn add_manual(&mut self) {
        if let Some(row) = self.manual_candidate() {
            let mut rows = self.rows().to_vec();
            rows.push(row);
            self.replace(rows);
            self.manual_model.clear();
        }
    }
    pub fn candidate(&self) -> Option<Value> {
        let choice = self.choices.get(self.selected?)?;
        if self.rows().len() >= 4 || self.rows().iter().any(|v| same_model(choice, v)) {
            return None;
        }
        let mut row = json!({"mode":"cloud","provider":choice["provider"],"model":choice["model"]});
        match self.reasoning {
            Reasoning::Inherit => {}
            Reasoning::Toggle(value) if choice["reasoning_toggle"] == true => {
                row["reasoning_enabled"] = value.into()
            }
            Reasoning::Toggle(_) => return None,
            Reasoning::Effort(i) => {
                row["reasoning_effort"] = choice["reasoning_efforts"].get(i)?.clone()
            }
        }
        Some(row)
    }

    pub fn add(&mut self) {
        if let Some(item) = self.candidate() {
            let mut rows = self.rows().to_vec();
            rows.push(item);
            self.replace(rows);
            self.selected = None;
            self.reasoning = Reasoning::Inherit;
            self.search.clear();
            self.page = 0;
        }
    }

    pub fn wait_value(&self) -> Option<serde_json::Number> {
        let number: serde_json::Number = self.wait.trim().parse().ok()?;
        let digits = |s: &str| {
            s.split(['e', 'E'])
                .next()
                .unwrap_or_default()
                .replace('.', "")
                .trim_matches('0')
                .to_owned()
        };
        let value = number.as_f64()?;
        ((0.0..=600.0).contains(&value) && digits(self.wait.trim()) == digits(&number.to_string()))
            .then_some(number)
    }

    pub fn proposal(&self) -> Option<Value> {
        let mut next = self.current.clone();
        next["max_wait_seconds"] = Value::Number(self.wait_value()?);
        Policy::config(&next)?;
        if same_policy(&next, &self.before) {
            return None;
        }
        for chain in Chain::ALL {
            let old = chain.rows(&self.before);
            let new = chain.rows(&next);
            if old.is_some() && new.is_none() {
                return None;
            }
            let rows = new.unwrap_or_default();
            for row in rows {
                if old.is_none_or(|v| !v.contains(row))
                    && ((!self.listed(row) && !self.explicit(row))
                        || rows.iter().filter(|r| same_model(r, row)).count() != 1)
                {
                    return None;
                }
            }
        }
        Some(next)
    }

    pub fn approve(self, request: &str, now: Instant) -> Option<(Value, Receipt)> {
        if !self.current(now) || self.reviewing.as_ref()? != &self.proposal()? {
            return None;
        }
        let manual = Chain::ALL.iter().any(|chain| {
            chain
                .rows(&self.current)
                .unwrap_or_default()
                .iter()
                .any(|row| {
                    chain
                        .rows(&self.before)
                        .is_none_or(|old| !old.contains(row))
                        && !self.listed(row)
                })
        });
        let receipt = Receipt {
            id: self.edit_id,
            previous: self.revision,
            config: self.reviewing?,
        };
        let mut cmd = json!({"type":"provider-recovery:confirm","request_id":request,
            "edit_id":receipt.id,"expected_revision":receipt.previous,"approved":true,"config":receipt.config});
        if manual {
            cmd["allow_explicit"] = true.into();
        }
        Some((cmd, receipt))
    }
}

pub(super) struct Receipt {
    id: String,
    previous: String,
    config: Value,
}

impl Receipt {
    pub fn verify(&self, result: &Value) -> Option<Policy> {
        if result.as_object()?.len() != 8
            || result["edit_id"] != self.id
            || result["previous_revision"] != self.previous
            || result["revision"] == self.previous
            || result["status"] != "saved"
            || result["python_reapproval_required"] != true
            || !same_policy(&result["config"], &self.config)
        {
            return None;
        }
        Policy::parse(result)
    }
}
