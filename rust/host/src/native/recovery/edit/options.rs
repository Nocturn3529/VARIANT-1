use super::{ensure, json, policy, Catalog, Invalid, ModelCatalog, Policy, Result, Value};
use variant1_host::{credentials::subscription, models::ChatProfile};

const LIMIT: usize = 2048;
const INVALID: Invalid = Invalid("Review the complete recovery settings and choose listed models.");

fn visible(label: &str, limit: usize) -> bool {
    label.trim() == label
        && policy::bounded(label, limit)
        && !label.contains("[credential redacted]")
        && !label.chars().any(|c| matches!(c,
            '\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

fn valid(row: &Value) -> bool {
    row["provider"].as_str().is_some_and(|s| visible(s, 200))
        && row["model"].as_str().is_some_and(|s| visible(s, 512))
        && row
            .get("reasoning_effort")
            .is_none_or(|v| v.as_str().is_some_and(|s| visible(s, 32)))
}

fn routes(config: &Value) -> impl Iterator<Item = &Value> {
    std::iter::once(&config["fallback_routes"])
        .chain(
            config["auxiliary_routes"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values()),
        )
        .flat_map(|chain| chain.as_array().into_iter().flatten())
}

fn digits(number: &serde_json::Number) -> String {
    number
        .as_str()
        .split(['e', 'E'])
        .next()
        .unwrap_or_default()
        .replace('.', "")
        .trim_matches('0')
        .to_owned()
}

fn preserves(raw: &Value, projected: &Value) -> bool {
    match raw {
        Value::Array(items) => projected.as_array().is_some_and(|rows| {
            items.len() == rows.len() && items.iter().zip(rows).all(|(a, b)| preserves(a, b))
        }),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, v)| projected.get(key).is_some_and(|next| preserves(v, next))),
        Value::Number(value) => {
            raw == projected
                || projected.as_number().is_some_and(|other| {
                    value.as_f64() == other.as_f64() && digits(value) == digits(other)
                })
        }
        _ => raw == projected,
    }
}

pub(super) fn read(settings: &Value) -> Result<Policy> {
    let policy = Policy::stored(settings)?;
    ensure!(
        settings
            .get("provider_recovery")
            .is_none_or(|raw| preserves(raw, &policy.config))
            && routes(&policy.config).all(valid),
        INVALID
    );
    Ok(policy)
}

pub(super) fn choices(settings: &Value, models: &ModelCatalog) -> (Vec<Value>, bool) {
    let mut choices = Vec::new();
    for group in models.providers.as_array().into_iter().flatten() {
        let Some(provider) = group["id"].as_str() else {
            continue;
        };
        if group["mode"] != "cloud"
            || group["configured"] != true
            || ChatProfile::subscription_base(provider).is_some()
            || subscription::xai_restricted(&settings["cloud"], provider)
            || !visible(provider, 200)
        {
            continue;
        }
        for row in group["models"].as_array().into_iter().flatten() {
            let Some(model) = row["id"].as_str() else {
                continue;
            };
            let Some(efforts) = row["reasoning_efforts"].as_array() else {
                continue;
            };
            if row["selectable"] != true
                || !visible(model, 512)
                || efforts.len() > 16
                || !efforts
                    .iter()
                    .all(|v| v.as_str().is_some_and(|s| visible(s, 32)))
            {
                continue;
            }
            if choices.len() == LIMIT {
                return (choices, true);
            }
            choices.push(json!({"mode":"cloud","provider":provider,"model":model,
                "reasoning_efforts":efforts,"reasoning_toggle":row["reasoning_toggle"]==true}));
        }
    }
    (choices, false)
}

fn matches(choice: &Value, row: &Value) -> bool {
    choice["mode"] == row["mode"]
        && choice["provider"] == row["provider"]
        && choice["model"] == row["model"]
}

fn listed(choices: &[Value], row: &Value) -> bool {
    choices
        .iter()
        .find(|choice| matches(choice, row))
        .is_some_and(|choice| {
            row.get("reasoning_effort").is_none_or(|effort| {
                choice["reasoning_efforts"]
                    .as_array()
                    .is_some_and(|values| values.contains(effort))
            }) && (row.get("reasoning_enabled").is_none() || choice["reasoning_toggle"] == true)
        })
}

// An explicit route is a saved preference. Only an available, resolved
// model can later be offered for a turn, with a separate confirmation.
pub(super) fn providers(settings: &Value) -> Vec<String> {
    let mut names = ChatProfile::builtin_providers()
        .filter(|id| {
            ChatProfile::subscription_base(id).is_none()
                && !subscription::xai_restricted(&settings["cloud"], id)
                && variant1_host::models::DesktopProvider::named(id).is_none()
                && *id != variant1_host::models::foundry::ID
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for item in settings["cloud"]["custom_endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64)
    {
        if let Some(id) = item["id"].as_str().filter(|id| {
            id.starts_with("custom-")
                && (8..=80).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
        }) {
            names.push(id.into());
        }
    }
    names.push("local".into());
    names.sort();
    names.dedup();
    names
}

fn explicit(ids: &[String], row: &Value) -> bool {
    let Some(id) = row["provider"].as_str() else {
        return false;
    };
    let Some(model) = row["model"].as_str() else {
        return false;
    };
    row.as_object().is_some_and(|o| o.len() == 3)
        && ids.iter().any(|s| s == id)
        && row["mode"] == if id == "local" { "local" } else { "cloud" }
        && !model.contains("://")
        && !model.starts_with('/')
        && !model.contains('\\')
        && model.split('/').all(|s| !matches!(s, "." | ".." | ""))
        && !["sk-", "ghp_", "github_pat_", "hf_", "AIza", "Bearer "]
            .iter()
            .any(|s| model.starts_with(s))
}

pub(super) fn review(
    catalog: &Catalog,
    settings: &Value,
    models: &ModelCatalog,
    config: &Value,
    accept_explicit: bool,
) -> Result<Policy> {
    let before = read(settings)?.config;
    let next = Policy::normalize(config)?;
    let after = &next.config;
    ensure!(
        preserves(config, after)
            && preserves(after, config)
            && routes(after).all(valid)
            && *after != before,
        INVALID
    );
    let (available, _) = choices(settings, models);
    let ids = providers(settings);
    let verify = |old: &Value, new: &Value| -> Result<()> {
        let rows = new.as_array().ok_or(INVALID)?;
        for row in rows {
            if old.as_array().is_some_and(|items| items.contains(row)) {
                continue;
            }
            ensure!(
                (listed(&available, row) || (accept_explicit && explicit(&ids, row)))
                    && rows.iter().filter(|v| matches(v, row)).count() == 1,
                INVALID
            );
            policy::validate(catalog, settings, row)?;
        }
        Ok(())
    };
    verify(&before["fallback_routes"], &after["fallback_routes"])?;
    for key in policy::PROFILES {
        let old = &before["auxiliary_routes"][key];
        if let Some(rows) = after["auxiliary_routes"].get(key) {
            verify(old, rows)?;
        } else {
            ensure!(old.is_null(), INVALID);
        }
    }
    Ok(next)
}
