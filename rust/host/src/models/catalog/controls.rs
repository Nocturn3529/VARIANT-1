use super::{ChatProfile, Value};
use serde_json::json;

#[derive(Default)]
pub(super) struct Controls {
    efforts: Vec<&'static str>,
    default: Option<&'static str>,
    toggle: bool,
    default_enabled: Option<bool>,
    mandatory: Option<bool>,
    supported: Option<bool>,
    restore_only: bool,
}

pub(super) enum Selection {
    Automatic,
    Effort(&'static str),
    Enabled(bool),
}

impl Selection {
    pub(super) fn apply(self, profile: ChatProfile) -> Option<ChatProfile> {
        match self {
            Self::Automatic => Some(profile),
            Self::Effort(level) => profile.with_reasoning_effort(level).ok(),
            Self::Enabled(enabled) => profile.with_reasoning_enabled(enabled).ok(),
        }
    }

    pub(super) fn write(self, route: &mut Value) {
        match self {
            Self::Automatic => (),
            Self::Effort(level) => route["reasoning_effort"] = json!(level),
            Self::Enabled(enabled) => route["reasoning_enabled"] = json!(enabled),
        }
    }
}

impl Controls {
    pub(super) fn new(profile: &ChatProfile, model: &Value) -> Self {
        let policy = profile.policy();
        if policy == "openrouter" && model.is_object() {
            return Self::openrouter(model);
        }
        let advertised =
            !matches!(policy, "xai" | "upstage" | "openrouter") && profile.reasoning_supported();
        Self {
            efforts: profile.reasoning_efforts().to_vec(),
            default: profile.default_reasoning_effort(),
            toggle: profile.reasoning_toggle(),
            default_enabled: profile.default_reasoning_enabled(),
            mandatory: profile
                .contract
                .as_ref()
                .and_then(|contract| contract.mandatory),
            supported: (profile.contract.is_some()
                || profile.workspace_reasoning.is_some()
                || advertised)
                .then_some(advertised),
            restore_only: policy == "openrouter",
        }
    }

    fn openrouter(row: &Value) -> Self {
        let raw = &row["reasoning"];
        let supported = raw.is_object()
            || row["supported_parameters"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v == "reasoning"));
        let mandatory = raw["mandatory"].as_bool();
        let default_enabled = raw["default_enabled"].as_bool();
        let mut efforts: Vec<_> = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|&level| !(mandatory == Some(true) && level == "none"))
            .filter(|&level| match raw.get("supported_efforts") {
                Some(Value::Null) => true,
                Some(Value::Array(values)) => values.iter().any(|item| item == level),
                _ => false,
            })
            .collect();
        let toggle = mandatory == Some(false) && efforts.is_empty();
        if mandatory == Some(false) && !toggle && !efforts.contains(&"none") {
            efforts.insert(0, "off");
        }
        let advertised = &raw["default_effort"];
        let default = if mandatory != Some(true)
            && (default_enabled == Some(false) || advertised == "none")
        {
            efforts
                .iter()
                .copied()
                .find(|v| matches!(*v, "none" | "off"))
        } else {
            efforts
                .iter()
                .copied()
                .find(|&v| v != "off" && advertised == v)
        };
        Self {
            efforts,
            default,
            toggle,
            default_enabled,
            mandatory,
            supported: Some(supported),
            restore_only: false,
        }
    }

    pub(super) fn write(&self, row: &mut Value) {
        row["reasoning_efforts"] = json!([]);
        if self.restore_only {
            return;
        }
        row["reasoning_efforts"] = json!(self.efforts);
        if let Some(value) = self.default {
            row["default_reasoning_effort"] = json!(value);
        }
        for (key, value) in [
            ("reasoning_supported", self.supported),
            ("reasoning_toggle", self.toggle.then_some(true)),
            ("reasoning_mandatory", self.mandatory),
            ("reasoning_default_enabled", self.default_enabled),
        ] {
            if let Some(value) = value {
                row[key] = json!(value);
            }
        }
    }

    pub(super) fn select(&self, route: &Value, restore: bool) -> Option<Selection> {
        let effort = match route.get("reasoning_effort") {
            None | Some(Value::Null) => String::new(),
            Some(value) => value.as_str()?.trim().to_ascii_lowercase(),
        };
        let toggle = match route.get("reasoning_enabled") {
            None => None,
            Some(Value::Null) if restore => None,
            Some(value) => Some(value.as_bool()?),
        };
        if self.restore_only && !restore && (!effort.is_empty() || toggle.is_some()) {
            return None;
        }
        if let Some(enabled) = toggle {
            return (self.toggle && effort.is_empty()).then_some(Selection::Enabled(enabled));
        }
        if effort.is_empty() {
            return Some(self.default.map_or(Selection::Automatic, Selection::Effort));
        }
        self.efforts
            .iter()
            .copied()
            .find(|&v| v == effort)
            .map(Selection::Effort)
    }
}
