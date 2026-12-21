use super::{Failure, INVALID, Report, Row, Source};
use serde::{Deserialize, de};
use std::collections::BTreeMap;

mod artifacts;
mod jobs;
mod notices;

fn present<'de, D: de::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

const SCHEMA: &str = "variant1.profile-check.v1";
const RECEIPTS: [(&str, &str); 5] = [
    ("run_settlements", "Settled runs"),
    ("budget_events", "Budget events"),
    ("budget_charges", "Budget charges"),
    ("tool_admissions", "Admitted tool calls"),
    ("tool_outcomes", "Tool outcomes"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blocked {
    schema: String,
    status: String,
    reason: String,
}

#[derive(Deserialize)]
struct Comparison {
    verified_history: History,
    verified_receipts: Counts,
    #[serde(default, deserialize_with = "present")]
    verified_artifacts: Option<artifacts::Comparison>,
    trial_additions: Counts,
    trial_profile: Profile,
    #[serde(flatten)]
    original: Profile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    branches: u64,
    extended_branches: u64,
    nodes: u64,
    edges: u64,
    turns: u64,
}

struct Counts(BTreeMap<String, u64>);

impl<'de> Deserialize<'de> for Counts {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> de::Visitor<'de> for Unique {
            type Value = Counts;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("unique nonnegative counts")
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Counts, M::Error> {
                let mut counts = BTreeMap::new();
                while let Some((name, count)) = map.next_entry::<String, u64>()? {
                    if counts.len() >= 9 || counts.insert(name, count).is_some() {
                        return Err(de::Error::custom("invalid counts"));
                    }
                }
                Ok(Counts(counts))
            }
        }
        d.deserialize_map(Unique)
    }
}

#[derive(Deserialize)]
struct Profile {
    schema: String,
    status: String,
    profile_scope: Option<String>,
    host_locks_verified: bool,
    warnings: Vec<String>,
    verified_upgrades: Vec<String>,
    #[serde(default)]
    stores: artifacts::Stores,
    #[serde(default, deserialize_with = "present")]
    artifact_integrity: Option<artifacts::Integrity>,
    #[serde(default, deserialize_with = "present")]
    work_recovery: Option<jobs::Recovery>,
}

impl Profile {
    fn notices(&self, source: Source, trial_warning: bool) -> Result<Vec<&'static str>, Failure> {
        let scope = match source {
            Source::Standalone => None,
            Source::Development => Some("development"),
            Source::Electron => Some("electron"),
        };
        let expected = if self.warnings.is_empty() {
            "ok"
        } else {
            "review"
        };
        let has = |name| self.warnings.iter().any(|s| s == name);
        if self.schema != SCHEMA
            || self.status != expected
            || self.profile_scope.as_deref() != scope
            || !self.verified_upgrades.iter().any(|s| s == "conversations")
            || has("legacy_ownership_unverified") == self.host_locks_verified
            || has("trial_needs_review") != trial_warning
            || self.warnings.len() > 128
        {
            return Err(INVALID);
        }
        let mut result = Vec::new();
        for warning in &self.warnings {
            if warning == "trial_needs_review" {
                continue;
            }
            let text = notices::warning(warning);
            if !result.contains(&text) {
                result.push(text);
            }
        }
        Ok(result)
    }
}

pub(super) fn parse(
    bytes: &[u8],
    code: i32,
    source: Source,
    verify_artifacts: bool,
) -> Result<Report, Failure> {
    if code == 1 {
        let blocked: Blocked = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        return Err(if blocked.schema == SCHEMA && blocked.status == "blocked" {
            Failure {
                message: notices::blocked(&blocked.reason),
            }
        } else {
            INVALID
        });
    }
    if code != 0 {
        return Err(INVALID);
    }
    let data: Comparison = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let trial = data.trial_profile.notices(Source::Standalone, false)?;
    let original = data.original.notices(source, !trial.is_empty())?;
    let artifacts = artifacts::project(
        verify_artifacts,
        data.verified_artifacts,
        &data.original,
        &data.trial_profile,
    )?;
    let prior = data.verified_history;
    if prior.extended_branches > prior.branches {
        return Err(INVALID);
    }
    let mut old = data.verified_receipts.0;
    let mut extra = data.trial_additions.0;
    let mut rows = Vec::new();
    for (name, label, count) in [
        ("live_branches", "Live branches", prior.branches),
        ("nodes", "Chat nodes", prior.nodes),
        ("edges", "Chat links", prior.edges),
        ("turns", "Turns", prior.turns),
    ] {
        rows.push(Row {
            label,
            retained: Some(count),
            added: extra.remove(name).ok_or(INVALID)?,
        });
    }
    for (key, label) in RECEIPTS {
        if let Some(added) = extra.remove(key) {
            rows.push(Row {
                label,
                retained: old.remove(key),
                added,
            });
        }
    }
    if !old.is_empty()
        || !extra.is_empty()
        || rows
            .iter()
            .any(|row| row.retained.unwrap_or(0).saturating_add(row.added) > i64::MAX as u64)
    {
        return Err(INVALID);
    }
    Ok(Report {
        extended_branches: prior.extended_branches,
        original_jobs: data.original.jobs()?,
        trial_jobs: data.trial_profile.jobs()?,
        artifacts,
        original,
        trial,
        rows,
    })
}
