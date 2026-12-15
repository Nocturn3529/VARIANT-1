use super::{Failure, Profile, INVALID};
use crate::host::compare::{Artifacts, Files, Row};
use serde::Deserialize;

#[derive(Default, Deserialize)]
pub(super) struct Stores {
    #[serde(default, deserialize_with = "super::present")]
    artifacts: Option<Counts>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Integrity {
    NoIndex {},
    Verified { objects: u64, bytes: u64 },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Comparison {
    NoOriginalIndex {},
    Retained { retained: Counts, added: Counts },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Counts {
    objects: u64,
    grants: u64,
    semantic_grants: u64,
    retired_scopes: u64,
}

impl Counts {
    fn values(&self) -> [u64; 4] {
        [
            self.objects,
            self.grants,
            self.semantic_grants,
            self.retired_scopes,
        ]
    }
}

impl Profile {
    fn files(&self) -> Result<Option<Files>, Failure> {
        let upgraded = self.verified_upgrades.iter().any(|v| v == "artifacts");
        match (&self.artifact_integrity, &self.stores.artifacts, upgraded) {
            (Some(Integrity::NoIndex {}), None, false) => Ok(None),
            (Some(Integrity::Verified { objects, bytes }), Some(index), true)
                if (*objects > 0 || *bytes == 0)
                    && *objects <= i64::MAX as u64
                    && index.values().iter().all(|n| *n <= i64::MAX as u64)
                    && *objects >= index.objects
                    && *objects - index.objects <= index.grants =>
            {
                Ok(Some(Files {
                    objects: *objects,
                    bytes: *bytes,
                }))
            }
            _ => Err(INVALID),
        }
    }
}

pub(super) fn project(
    requested: bool,
    comparison: Option<Comparison>,
    before: &Profile,
    after: &Profile,
) -> Result<Option<Artifacts>, Failure> {
    if !requested {
        if comparison.is_some()
            || before.artifact_integrity.is_some()
            || after.artifact_integrity.is_some()
        {
            return Err(INVALID);
        }
        return Ok(None);
    }
    let original = before.files()?;
    let trial = after.files()?;
    let mut rows = Vec::new();
    match (comparison, original, trial) {
        (Some(Comparison::NoOriginalIndex {}), None, _) => {}
        (Some(Comparison::Retained { retained, added }), Some(old), Some(new))
            if old.objects <= new.objects && old.bytes <= new.bytes =>
        {
            let prior = before.stores.artifacts.as_ref().ok_or(INVALID)?;
            let current = after.stores.artifacts.as_ref().ok_or(INVALID)?;
            if retained.values() != prior.values() {
                return Err(INVALID);
            }
            let labels = [
                "Indexed objects",
                "Access grants",
                "Typed access grants",
                "Retired scopes",
            ];
            for (((label, kept), extra), observed) in labels
                .into_iter()
                .zip(retained.values())
                .zip(added.values())
                .zip(current.values())
            {
                if kept.checked_add(extra) != Some(observed) {
                    return Err(INVALID);
                }
                rows.push(Row {
                    label,
                    retained: Some(kept),
                    added: extra,
                });
            }
        }
        _ => return Err(INVALID),
    }
    Ok(Some(Artifacts {
        original,
        trial,
        rows,
    }))
}
