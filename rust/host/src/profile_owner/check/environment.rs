use super::Check;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{env, path::Path};

const DATABASES: &[(&str, &str)] = &[
    (
        "VARIANT1_CONVERSATION_DB",
        "data/conversations/conversations.sqlite3",
    ),
    ("VARIANT1_WORK_DB", "data/work/work.sqlite3"),
    ("VARIANT1_AGENT_SNAPSHOT_DB", "data/agent/snapshots.sqlite3"),
    ("VARIANT1_AGENT_SNAPSHOT_DIR", "data/agent"),
    ("VARIANT1_EXECUTION_DB", "data/execution/execution.sqlite3"),
    ("VARIANT1_CODING_DB", "data/coding/coding.sqlite3"),
    ("VARIANT1_CODING_WORKTREE_ROOT", "data/coding/worktrees"),
    (
        "VARIANT1_BROWSER_FABRIC_DB",
        "data/browser/browser-fabric.sqlite3",
    ),
    ("VARIANT1_BROWSER_PROFILE_ROOT", "data/browser/profiles"),
];

const PYTHON_DATABASES: &[(&str, &str)] = &[(
    "VARIANT1_DESKTOP_FABRIC_DB",
    "data/desktop/desktop-fabric.sqlite3",
)];

const SETTINGS: &[(&str, &str)] = &[
    ("VARIANT1_CONFIG", "config"),
    ("VARIANT1_AUTOMATIONS", "config/automations.json"),
];

const PYTHON_SETTINGS: &[(&str, &str)] = &[
    ("VARIANT1_LLM_CONFIG", "config/llm_config.json"),
    ("VARIANT1_MESSAGING_CONFIG", "config/messaging.json"),
    ("VARIANT1_TOOLS_CONFIG", "config/tools.json"),
];

fn python_dev_reset() -> bool {
    env::var("VARIANT1_DEV_RESET").is_ok_and(|value| {
        let value =
            value.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
        ["1", "true", "yes", "on"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
    })
}

fn redirected(path: &Path, root: &Path, selectors: &[(&str, &str)]) -> bool {
    selectors.iter().any(|&(key, name)| {
        env::var_os(key).is_some_and(|value| {
            !value.is_empty()
                && Path::new(&value) != path.join(name)
                && Path::new(&value) != root.join(name)
        })
    })
}

pub(crate) fn trial_storage(profile: &Path) -> Result<()> {
    ensure!(
        !redirected(profile, profile, DATABASES) && !redirected(profile, profile, SETTINGS),
        "trial storage must use standard profile paths"
    );
    Ok(())
}

impl Check {
    pub(super) fn inspect_worker_selection(&mut self, settings: &Value) -> Result<()> {
        if let Some(worker) = settings["action_surface"]["kernel"].get("worker_executable") {
            let path = worker.as_str().context("invalid worker executable")?;
            if !path.trim().is_empty() {
                self.warnings.push("custom_kernel_worker");
            }
        }
        Ok(())
    }

    pub(super) fn environment(&mut self, path: &Path, root: &Path) {
        for (native, legacy, warning) in [
            (DATABASES, PYTHON_DATABASES, "custom_database_locations"),
            (SETTINGS, PYTHON_SETTINGS, "custom_settings_locations"),
        ] {
            if redirected(path, root, native) || redirected(path, root, legacy) {
                self.warnings.push(warning);
            }
        }
        if python_dev_reset() {
            self.warnings.push("python_dev_reset");
        }
    }
}
