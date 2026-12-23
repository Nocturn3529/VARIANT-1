# Profile inspection and startup checks

[Host guide](../NATIVE_HOST.md) · [Footer, usage and saved context](../desktop/activity.md)

References to Electron and the Python host describe older builds and their
saved profiles. The [current app](../NATIVE_MIGRATION.md) runs Rust services
and keeps CPython for worker tasks.

## Inspect a stopped profile

Quit both hosts. Keep a backup and use a disposable copy for migration trials. From a source checkout, the following command builds just the host and inspects the named profile. It skips the worker probe and desktop startup. Supply absolute paths outside the checkout.

```sh
cargo native --check-profile "/absolute/path/to/profile-copy"
```

If you already have the host executable, run it directly.

```sh
variant1-host --check-profile "/absolute/path/to/profile-copy"
```

### Profile folders and permissions

If `data/astb/kernels` or `data/astb/mutation-workers` exists, it must be
an ordinary directory inside the profile. A file or redirected directory at
either location blocks the check and native startup. A new profile can omit
both directories. Inspection leaves them absent. Keep the profile and its
worker directories in place until the host exits.

On macOS and Linux, `profile_directory_permissions` flags the profile
folder and `config_directory_permissions` flags the `config` folder inside
it. To open that profile, the native host requires the current user to own
both folders. Neither folder can allow group or other users to write to it.
If this check fails during native startup, the host exits with code 77.
The desktop asks you to check both folders, even when the profile contains
an earlier connection record. Leave the connection record in place while
you check the folder permissions.

The stopped check leaves permissions unchanged. You can still make a
separate copy. The copy report describes the source. Check the new copy
separately before launch because its folder permissions can differ.

A `custom_kernel_worker` warning means `action_surface.kernel.worker_executable`
in `config/llm_config.json` selects a custom worker. The source host can use
that executable for notebook cells, including on a trial. The packaged host
requires its bundled worker and refuses this setting. Review the setting on
the stopped copy before changing hosts. The offline check does not open or
validate the executable.

### Read the store inventory

The command takes existing desktop, host, settings, work, messaging, kernel, execution and coding locks. Close the desktop even if its host has already stopped. It reads local configuration and checks the databases for conversations, work, sessions, cells, kernel file grants, tool receipts, tool catalogs, agent snapshots, execution, coding, external context and extensions. The snapshot counts cover saved threads, checkpoints and unfinished runs. The report omits checkpoint contents. It reports counts and warnings as `variant1.profile-check.v1` JSON. It leaves the profile unchanged. It never starts a listener or worker, decrypts a key, contacts a provider or runs recovery.

`stores.context` counts saved context views and any sources that still need conversion to the stream index. The upgrade rehearsal checks the saved views and searchable text on a temporary copy. It verifies that each older source still resolves to the same record in its view. It reports counts only.

`stores.extensions` counts installed package versions, active choices, chat pins and development mounts. With `review_active_plugins`, review these settings before opening the profile. A development mount may refer to code outside the copy. The check leaves the source folders alone and runs no plugin code. With `archive_legacy_plugins`, the upgrade rehearsal tests the native archive step on a temporary copy. The counts describe the original catalog.

`stores.mcp_requests` counts requests from package connectors, requests with unknown outcomes and retired chats. These records live in `data/extensions/mcp-requests.sqlite3`. The host checks that index separately from directly configured MCP servers. An `uncertain_effects` warning means you should confirm the result of earlier work before retrying it.

`stores.artifacts` counts indexed kernel files, access grants, grants for specific uses and retired scopes. The upgrade rehearsal checks the index on a temporary copy, including the rows that an older grant-only database needs. It leaves the original index and files untouched.

To check file contents, append `--verify-artifacts` to a stopped-profile check. This can take longer on a large profile. It reads each indexed file in chunks and verifies the byte count and SHA-256 digest. A missing, redirected, hard-linked or changed file blocks the check. `artifact_integrity` gives the verified object count and total bytes, or `no_index` when there is no index to check. This covers indexed kernel files only. It cannot establish the completeness of unindexed files, external projects or links in message text.

```sh
cargo native --check-profile "$SOURCE" --verify-history "$TRIAL" --verify-upgrade --verify-artifacts
```

With `--verify-history`, the host checks both sets of files. It also checks that the trial retains each original index row, including retired scopes. It compares the saved rows before any temporary backfill. Read `verified_artifacts.retained` and `verified_artifacts.added` separately. Review new grants before returning to an earlier app because they can expand access. A result of `no_original_index` means there was no earlier index to compare. For a development checkout, use `--check-development-profile` in place of `--check-profile "$SOURCE"`. For an installed Electron profile, use `--check-electron-profile "$SOURCE"`.

`stores.catalog` counts chat mounts, saved catalog layouts and custom tool drafts, versions and receipts when present. With `--verify-upgrade`, the host checks each stored layout against its release ID and compares catalog and authoring records before and after migration on a temporary copy. `preserve_custom_tools` means the profile contains saved work that a later **Context → Tools → Update catalog** can remove for the selected chat. Keep the original profile. The check does not activate tools or establish compatibility with the current release.

When the optional browser journal is present, `browser_journal` reports its structural inventory separately. The check takes the existing browser lock without reading key contents. It checks for a private key file, an identity marker and consistent operation and event rows. It never authenticates individual records. `pending_browser_operations` means some actions have no final receipt. Inspect the affected tabs before acting again. `browser_journal_unavailable` means the inventory is incomplete. Keep the original directory intact and resolve the warning before relying on browser history.

### Check upgrades and exit status

For a closer check, append `--verify-upgrade`. The host copies each existing database into a separate temporary SQLite database, runs the same schema changes used during native startup and checks database integrity and references. It compares saved records including messages, branch heads, input tickets, job identities and states, settlement receipts, cell history and saved checkpoints. For an existing agent snapshot database it checks the active thread heads, writes a test checkpoint to the temporary copy, verifies its contents and rolls the transaction back. For the execution store, it rehearses recovery of unfinished terminals and processes in a transaction on the copy. It rolls back the transaction without looking up a process or sending a signal. For tool receipts it verifies that startup can mark unfinished operations as having an unknown effect on the temporary copy. It rolls back the change without running any tool. SQLite may use temporary disk space for large stores. The copies close and disappear before the command returns.

The `verified_upgrades` list names the stores that passed. When you combine `--verify-upgrade` with `--verify-copy`, both the source and the backup must pass. An empty list means the profile contains no databases to test. A failure such as `work_upgrade_failed` identifies the affected store without revealing its contents. Preserve the original profile for the previous host. A successful schema check still leaves startup recovery, account access and rollback to be tested separately.

| Result | How to proceed |
| --- | --- |
| `ok` (exit 0) | The inspected files passed these checks. Verify the actual handoff and rollback separately. |
| `review` (exit 0) | Inspect the warnings. Check ownership on legacy copies without both locks. Review credential access, unfinished work, pending replies and uncertain effects before switching hosts. |
| `blocked` (exit 1) | Stop. A host may still own the profile, a store may need recovery, or the format may be unsupported. For a pending SQLite journal, let the original host finish recovery and shut down cleanly before making a fresh copy. Preserve all sidecar files. |
| Exit 2 | Check the options and supply absolute paths. |

### Custom locations and older settings

Inspection covers the standard database locations in the named profile. It does not assess custom storage locations, access to a selected model or availability of tools. A surviving connection record alone cannot prove that a process is running. Leave recovery decisions to the owning host.

The `custom_database_locations` warning means that a database override points outside the standard checks. For a native source launch, `VARIANT1_CONVERSATION_DB`, `VARIANT1_WORK_DB` and `VARIANT1_AGENT_SNAPSHOT_DB` must name separate absolute files inside the selected profile. The snapshot file takes precedence over `VARIANT1_AGENT_SNAPSHOT_DIR`, which must also stay inside the profile when used. When moving a trial copy, update any custom paths to point at that copy. If the previous host used external databases, keep the originals backed up and verify their contents and location before switching. Clearing a path without transferring the associated data can make existing chats or jobs appear missing. Overrides for execution, coding worktrees and browser storage also trigger this warning. These development paths can refer to files outside the profile and need a separate review before a trial launch.

Keep custom database names separate from other services, their lock files, profile settings and `backend.json`. A database file cannot double as a directory containing another store.

Before returning to Python, run the check in the environment you plan to use. The report flags overrides visible to that process. It cannot predict the environment of a future login or desktop launch.

- `custom_database_locations` also covers a custom Desktop database selected by `VARIANT1_DESKTOP_FABRIC_DB`.
- `custom_settings_locations` flags nonstandard paths in `VARIANT1_CONFIG`, `VARIANT1_LLM_CONFIG`, `VARIANT1_TOOLS_CONFIG`, `VARIANT1_MESSAGING_CONFIG` or `VARIANT1_AUTOMATIONS`. A messaging override also selects the adjacent inbox and outbox database with the same basename and a `.sqlite3` extension. Check the files separately. A setting that matches the original can still point outside the trial.
- `python_dev_reset` means `VARIANT1_DEV_RESET` requests a development reset. The Python host can rebase older chat catalogs on startup. Remove the setting before opening a profile you intend to preserve.

These warnings compare settings without opening the override targets or reporting their values.

Startup stops before publishing a connection if a database or SQLite sidecar is redirected through a link, shared between writers, or left behind without its database. Exit code 78 identifies this storage check. Keep the files together and let the previous host finish any pending recovery.

The stopped check validates saved kernel limits, runtime profile, checkpoint options and execution limits using the startup rules. An invalid setting can cause `configuration_unavailable`. This check does not open a custom worker path, run a worker or test its installed packages.

When the session database contains a saved `session_control` record, the stopped check reads the same new-kernel and tool-mutation controls used at startup. A missing row in that table, a nonpositive revision or malformed controls can cause `check_session_store`. Older databases without that optional table remain supported. Keep both profiles intact and inspect the original database before opening either app.

The upgrade check also opens the transcript of every live branch on the temporary database. It follows the parent links and reads the saved message content and metadata, including messages older than the display limit. A missing head, a link to another conversation, a cycle or an unreadable message can cause `conversation_upgrade_failed`. The report contains no message text. Keep the original profile and backup intact while investigating. A failed switch in the native host leaves the previous chat selected.

### Projects moved between systems

If the report lists `foreign_project_paths`, check the affected chats before
running project tools. `stores.conversations.foreign_project_paths` counts
live chats whose saved project folder uses another operating system’s path
format. The check reads the stored text without opening folders or printing
their names. It cannot tell whether a local path still exists or refers to
the same files on another machine. Select the intended local folder in the
chat after transferring the project files separately.

The chat list shows the saved folder. If that folder or one of its parents
becomes a link to another directory, the host will refuse to use the new
destination as the chat’s working directory. Select the intended directory
explicitly to update the chat. On Windows, choose a folder on a local drive.
A replacement directory at the same ordinary path can still have different
contents. Check the files before resuming work.

### Review what can run after startup

On a stopped profile, `--check-profile` and `--copy-profile` report two saved
Electron preferences from `config/settings.json`. The warning
`electron_login_preference` means **Launch VARIANT-1 at login** was saved as enabled.
`electron_start_hidden` means Electron can open without showing a window.
If `review_electron_startup` appears, the checker could not read the preferences.
Check the operating system’s login items separately. The commands neither
query nor change them. Quit Electron fully before switching hosts, including
any instance running in the background.

The warning `startup_goal_pauses` means the native host will pause active chat goals when it opens this profile, including in trial mode. The count in `stores.work.active_goals` excludes cleared goals and retired chats. Checking or copying the profile leaves those goals unchanged. Review the last turn and remaining budget before choosing Resume in each chat.

The stopped-profile check and copy commands report `enabled_automations` when saved tasks are enabled. The count includes tasks waiting for a trigger. The host checks the task file with the scheduler’s validation rules before copying anything. A malformed task list blocks the operation with `automation_settings_unavailable`. The report omits task names, prompts and destinations.

Check `startup_automation_jobs` separately. An earlier manual run or scheduled job can remain queued after its schedule is disabled. The count in `stores.work.active_automations` includes queued, leased and running jobs. Resolve outstanding work in the original app before starting a copy that could access the same projects.

#### Work recovery and queued jobs

When `--verify-upgrade` finds work to recover or jobs in the queue, `work_recovery` previews the current startup reconciliation in a transaction on the temporary database. The host rolls it back before comparing the original records. `queued_jobs` includes jobs available later. `queued_automations` is the subset submitted for automation. These counts exclude cancellation requests. A job still needs an available handler and permission to run. `unknown_effect_jobs` and `recovered_operations` count interruptions with an uncertain result. Inspect the original result before considering any repeat. The check never starts the scheduler or delivers outbox messages.

If you see `review_job_ownership`, inspect `work_recovery.host_review` for each stopped profile. The Python host handles `python_install`, `python_recipe` and `python_extension`. An `unmatched_child` has no native assignment. A `conflicting_child` shares an identifier with a different assignment. Check the child and job records before deciding which host can safely proceed.

The `python_automation` group counts jobs with a saved completion reference or a final status from Python. The Rust scheduler leaves these jobs for Python to finish recording. A retry that was reserved but never started appears under `continuation` after the reservation expires. An interrupted running attempt stays uncertain. The check reads the job record only. A reference can be missing its file, and the count cannot establish whether a notification arrived. Inspect the original history and delivery records before reopening a profile. Starting Python can publish a saved result and send a notification. Do not rerun the task to recover its history.

Each group counts first attempts (`queued`), resumed attempts (`continuation`), and later attempts (`retry`) separately. All three can include future work. The `held` count covers waiting, paused, leased or running jobs, cancellation requests, retired chats and exhausted attempts without a continuation. The counts describe the rehearsal and grant no permission to run. Matching conversation histories can still have different queues. Keep both profiles stopped until you have checked the work and its effects. Opening the previous desktop normally selects its original profile.

Review `local_model_prewarm` and `managed_search_autostart` before opening the copy. These settings can start local processes. The `messaging_enabled` warning indicates a saved preference. Connecting still requires explicit activation and credentials.

Check `model_recipe_autostart` before returning to the Python host. The `autostart_recipes` count includes every saved model recipe marked for automatic launch. The native host keeps those settings without starting the recipes. Python considers the first enabled recipe and checks its destination before launch. An older remote recipe may need a fresh review. Inspect its server and credential choice before launching it manually or turning automatic launch off and back on. If `review_inference_recipes` appears, the check could not interpret the saved flags and omits the count. An unreadable file or invalid JSON stops the check or copy with `inference_recipes_unavailable`. Keep the original profile intact and inspect the file in a separate backup before retrying.

#### Delivery records

Review delivery records even if messaging is currently disabled. The `stores.messaging` counts come from the stopped gateway database. The `pending_messages` warning covers accepted inbound messages and pending outbound replies. Check `unconfirmed_inbound`, `unconfirmed_replies` and any `unconfirmed_chunks` before deciding whether to repeat an action. A single reply can span multiple chunks. The check does not display messages, contact adapters or retry delivery. The upgrade check rehearses the gateway schema on a temporary copy.

Work notifications have a separate queue. The `pending_work_notifications` warning includes notifications with an outstanding lease. The `failed_work_notifications` warning covers those marked dead. Check `stores.work.unfinished_operations` and `stores.work.unconfirmed_operations` for operations that remain unresolved even when the job queue is empty. These fields appear when the corresponding counts are positive.

In a profile with child-task accounting, `pending_child_charges` counts recorded usage awaiting a parent budget update. `unconfirmed_child_usage` counts interrupted runs awaiting reconciliation. `unknown_child_usage` counts runs whose usage recovery could not confirm. A limited budget can remain on hold. Do not resubmit tasks to settle a budget.

With `--verify-upgrade`, `stores.astb` also reports active chat budgets that would block a new turn before reconciliation. Each chat counts once, in the first matching row. Only positive counts appear. The check leaves balances unchanged and omits chat identifiers and amounts.

| Warning and count | What to review |
| --- | --- |
| `session_budgets_invalid` | The saved limits or usage cannot be interpreted. Check the original records before continuing. |
| `session_limits_reached` | Recorded usage has reached at least one configured limit. |
| `session_budgets_paused` | A saved budget pause remains even though the counters are below their limits. Check for unconfirmed usage. |
| `session_budgets_pending` | A limited chat is waiting for child accounting. Check the child records before sending more work. |
