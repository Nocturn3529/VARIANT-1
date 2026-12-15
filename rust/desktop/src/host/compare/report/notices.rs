pub(super) fn blocked(reason: &str) -> &'static str {
    match reason {
        "profile_busy_or_unsafe" | "electron_owner_unverified" | "history_unavailable" => {
            "Check that both apps are closed, the two folders are separate and both contain readable history."
        }
        "history_unverified" => {
            "The trial did not preserve all checked conversation history. Keep both copies and review the differences."
        }
        "receipts_unverified" => {
            "Some earlier receipts could not be confirmed. Keep both copies and check outcomes before retrying."
        }
        "check_artifact_store" | "artifact_upgrade_failed" | "trial_artifacts_unverified" => {
            "The saved file index could not be verified. Keep both profiles and their artifact folders together."
        }
        "artifact_content_unverified" | "artifact_history_unverified" => {
            "Some saved files or access records could not be verified. Keep both copies and check the original and trial separately."
        }
        "configuration_unavailable" => {
            "Check the saved configuration, including the runtime profile and kernel limits. Keep the original settings with each profile."
        }
        "check_session_store" => {
            "The chat database or its session controls could not be read. Preserve both copies and check the original before opening either app."
        }
        "check_mcp_request_store" | "mcp_request_upgrade_failed" => {
            "A package connector’s request history could not be verified. Keep both profiles and check the previous results before retrying."
        }
        "pending_sqlite_journal" => {
            "A database needs recovery. Keep its companion files together and preserve both profiles."
        }
        "profile_changed" => {
            "A profile changed during comparison. Close any writers before checking again."
        }
        "profile_unavailable" | "unrecognized_profile" => {
            "Select the profile folders that contain the application data. Check the original type and folder permissions."
        }
        "coding_worktree_location_conflict" => {
            "A coding worktree refers to another profile. Review the original worktrees before switching."
        }
        _ => {
            "The profiles could not be verified. Keep both copies and run the offline host check for details."
        }
    }
}

pub(super) fn warning(code: &str) -> &'static str {
    match code {
        "legacy_ownership_unverified" => {
            "Some ownership locks are missing. Make sure all writers are closed."
        }
        "custom_database_locations" => "Database overrides may point outside these checks.",
        "custom_settings_locations" => {
            "Settings overrides may select other files or a different messaging database."
        }
        "profile_directory_permissions" => {
            "Check the profile folder permissions. You must own the folder, and group and other users must have no write access."
        }
        "config_directory_permissions" => {
            "Check the config folder permissions. You must own the folder, and group and other users must have no write access."
        }
        "custom_kernel_worker" => {
            "The source app can use a custom Python worker for cells. The packaged app requires its own worker. Review the saved setting before switching."
        }
        "python_dev_reset" => "Remove the development reset setting before starting Python.",
        "connection_record_present" => {
            "A connection record remains. Check whether a host is still running."
        }
        "electron_runtime_excluded" | "development_runtime_excluded" => {
            "Runtime folders are excluded from the profile copy."
        }
        "electron_login_preference" => {
            "Check the saved launch-at-login preference and system login items."
        }
        "electron_start_hidden" => "Electron may start hidden.",
        "review_electron_startup" => "Check Electron startup preferences.",
        "enabled_automations" | "startup_automation_jobs" => {
            "Review scheduled and queued automations before launch."
        }
        "review_job_ownership" => {
            "Some jobs need the Python host or have unclear ownership. Check both profiles before starting a service or retrying work."
        }
        "startup_goal_pauses" => "Review goals that may be paused during startup.",
        "managed_search_autostart" => "Managed search may start automatically.",
        "model_recipe_autostart" | "local_model_prewarm" => {
            "Local models may start or load automatically."
        }
        "review_local_server" | "review_inference_recipes" => {
            "Check local model servers and launch settings."
        }
        "model_settings_missing" => "Model settings are missing.",
        "review_credential_access" => "Review which saved accounts the profile can use.",
        "absolute_local_model_path" => "Local models refer to fixed file paths.",
        "foreign_project_paths" => {
            "Select a local folder for projects from another operating system."
        }
        "managed_worktree_paths" => "Check managed worktree locations before opening a copy.",
        "review_active_plugins" | "archive_legacy_plugins" => {
            "Review installed plugins and keep any older plugin files."
        }
        "preserve_custom_tools" => "Keep a backup of custom tools before changing catalogs.",
        "messaging_enabled" => "Messaging is enabled. Check connections before launch.",
        "pending_messages" => "Review pending messages and prior delivery attempts.",
        "pending_browser_operations" | "browser_journal_unavailable" => {
            "Check the browser activity log for unfinished work."
        }
        "pending_work_notifications" | "failed_work_notifications" => {
            "Review pending or failed task notifications."
        }
        "unfinished_work" => "Some work remains unfinished.",
        "uncertain_effects" => {
            "An action may already have taken effect. Check the outcome before retrying."
        }
        "pending_receipt_confirmation" | "pending_reply" => {
            "Review incomplete receipts and replies before submitting another turn."
        }
        "pending_child_charges" | "unconfirmed_child_usage" | "unknown_child_usage" => {
            "Check agent usage and outstanding charges."
        }
        "session_budgets_invalid"
        | "session_budgets_paused"
        | "session_budgets_pending"
        | "session_limits_reached" => "Check chat budgets and usage limits.",
        _ => "The host reported another warning. Review the offline profile check for details.",
    }
}
