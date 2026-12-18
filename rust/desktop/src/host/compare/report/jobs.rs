use super::{Failure, Profile, INVALID};
use crate::host::compare::Jobs;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Recovery {
    queued_jobs: u64,
    queued_automations: u64,
    #[serde(default, deserialize_with = "super::present")]
    host_review: Option<Groups>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Groups {
    #[serde(default, deserialize_with = "super::present")]
    python_install: Option<Counts>,
    #[serde(default, deserialize_with = "super::present")]
    python_recipe: Option<Counts>,
    #[serde(default, deserialize_with = "super::present")]
    python_extension: Option<Counts>,
    #[serde(default, deserialize_with = "super::present")]
    unmatched_child: Option<Counts>,
    #[serde(default, deserialize_with = "super::present")]
    conflicting_child: Option<Counts>,
    #[serde(default, deserialize_with = "super::present")]
    python_automation: Option<Counts>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    queued: u64,
    continuation: u64,
    retry: u64,
    held: u64,
}

impl Profile {
    pub(super) fn jobs(&self) -> Result<Vec<Jobs>, Failure> {
        let warning = self.warnings.iter().any(|v| v == "review_job_ownership");
        let Some(recovery) = self.work_recovery.as_ref() else {
            return if warning {
                Err(INVALID)
            } else {
                Ok(Vec::new())
            };
        };
        if !self.verified_upgrades.iter().any(|key| key == "work")
            || recovery.queued_jobs > i64::MAX as u64
            || recovery.queued_automations > recovery.queued_jobs
            || warning != recovery.host_review.is_some()
        {
            return Err(INVALID);
        }
        let Some(groups) = &recovery.host_review else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::new();
        let mut pending = recovery.queued_jobs - recovery.queued_automations;
        let mut total = 0u64;
        for (label, group) in [
            ("Python runtime installs", &groups.python_install),
            ("Python model launches", &groups.python_recipe),
            ("Python extension requests", &groups.python_extension),
            ("Unmatched child tasks", &groups.unmatched_child),
            ("Conflicting child assignments", &groups.conflicting_child),
        ] {
            let Some(counts) = group else { continue };
            let Counts {
                queued,
                continuation,
                retry,
                held,
            } = *counts;
            let waiting = queued
                .checked_add(continuation)
                .and_then(|n| n.checked_add(retry))
                .ok_or(INVALID)?;
            pending = pending.checked_sub(waiting).ok_or(INVALID)?;
            let size = waiting.checked_add(held).ok_or(INVALID)?;
            total = total.checked_add(size).ok_or(INVALID)?;
            if size == 0 || total > i64::MAX as u64 {
                return Err(INVALID);
            }
            rows.push(Jobs {
                label,
                queued,
                continuation,
                retry,
                held,
            });
        }
        if let Some(counts) = &groups.python_automation {
            let results = counts
                .retry
                .checked_add(counts.continuation)
                .ok_or(INVALID)?;
            if counts.queued != 0
                || counts.held != 0
                || results == 0
                || results > recovery.queued_automations
                || total > i64::MAX as u64 - results
            {
                return Err(INVALID);
            }
            rows.push(Jobs {
                label: "Python automation results",
                queued: 0,
                continuation: counts.continuation,
                retry: counts.retry,
                held: 0,
            });
        }
        if rows.is_empty() {
            return Err(INVALID);
        }
        Ok(rows)
    }
}
