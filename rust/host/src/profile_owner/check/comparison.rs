use super::{artifacts, copy, history, receipts, Check};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;

impl Check {
    pub(super) fn inspect(
        &mut self,
        root: &Path,
        key: Option<&Path>,
        backup: Option<&Path>,
    ) -> Result<Value> {
        let mut report = self.run(root, key)?;
        if let Some(path) = backup {
            self.step = if self.compare_history {
                "history_unavailable"
            } else {
                "copy_unavailable"
            };
            if self.compare_history {
                copy::separate(root, path)?;
            }
            let mut other = Check {
                verify_upgrade: self.verify_upgrade,
                verify_artifacts: self.verify_artifacts,
                compare_history: self.compare_history,
                ..Check::default()
            };
            let comparison = other.run(path, None).inspect_err(|_| {
                if matches!(
                    other.step,
                    "check_artifact_store"
                        | "artifact_upgrade_failed"
                        | "artifact_content_unverified"
                ) {
                    self.step = if self.compare_history {
                        "trial_artifacts_unverified"
                    } else {
                        other.step
                    };
                } else if matches!(
                    other.step,
                    "check_mcp_request_store" | "mcp_request_upgrade_failed"
                ) {
                    self.step = other.step;
                } else if !self.compare_history && other.step == "coding_worktree_location_conflict"
                {
                    self.step = "copy_worktree_location_conflict";
                }
            })?;
            if self.compare_history {
                let before = self.history.as_ref().context("missing original history")?;
                let after = other.history.as_ref().context("missing trial history")?;
                self.step = "history_unverified";
                let (history, mut additions) = history::compare(before, after)?;
                report["verified_history"] = history;
                self.step = "receipts_unverified";
                report["verified_receipts"] =
                    receipts::compare(&self.ledgers, &other.ledgers, &mut additions)?;
                report["trial_additions"] = additions;
                if self.verify_artifacts {
                    self.step = "artifact_history_unverified";
                    report["verified_artifacts"] =
                        artifacts::compare(self.artifacts.as_ref(), other.artifacts.as_ref())?;
                }
                if !other.warnings.is_empty() {
                    self.warnings.push("trial_needs_review");
                    report["warnings"] = json!(self.warnings);
                    report["status"] = "review".into();
                }
                report["trial_profile"] = comparison;
            } else {
                self.step = "copy_unverified";
                report["verified_copy"] = copy::verify(root, path, self, &other)?;
            }
            self.step = "profile_changed";
            self.recheck()?;
            other.recheck()?;
        }
        Ok(report)
    }
}
