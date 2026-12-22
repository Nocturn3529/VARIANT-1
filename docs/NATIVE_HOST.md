# Rust host development

The source launcher uses the Rust desktop and Rust host. Rust owns the listener, storage, model loop and worker management. The model continues to call `ipython(category, code)` in a persistent CPython interpreter for its chat. Python code runs with the local user's privileges. Use trusted test inputs and a separate profile and project for experiments.

## Launch the native development app

For a dedicated checkout, follow [Set up only the Rust app](SETUP.md#set-up-only-the-rust-app) to prepare the worker and both Rust workspaces without npm. You can also use the [full development environment](SETUP.md#use-the-full-development-environment). The two Rust workspaces have separate lockfiles. If the dependency cache is empty, populate it once from the repository root.

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
```

Run `cargo native --check` to verify the checkout offline. It checks the worker entry points, protocol and dependency versions with the backend's isolated CPython interpreter. It also imports the pinned data packages in a temporary directory and checks their loaded versions before building the Rust host and desktop. The check does not start a server, open the desktop, select an account or create the application profile.

If a package fails to load, run the [source data verifier](NATIVE_WORKER.md#verify-a-source-environment) to see how far the imports get. Ordinary startup skips the full data import check. Optional browser components and platform permissions have separate checks.

Use `cargo native` to start the same pair, or `cargo native --release` for optimized builds. The launcher uses the executables reported by Cargo for the requested manifests. A build or worker check failure stops the launch. The desktop starts the native host, and the host starts a persistent CPython worker when a chat needs a cell.

For a disposable profile, supply `--profile-dir` with an absolute path outside the checkout. This overrides `VARIANT1_NATIVE_DATA_DIR` for the current launch. Otherwise the desktop uses its [dedicated profile](NATIVE_DESKTOP.md). For a copy of an existing profile, [pause background work during the trial](#open-a-copy-with-background-work-paused). Keep the regular app profile separate. To return to the regular native profile, quit the trial, unset `VARIANT1_NATIVE_DATA_DIR` and run `npm start`.

Both npm commands run the same offline Cargo launcher and skip the Electron build. Pass options after the npm argument separator.

```sh
npm start -- --check
npm start
npm run dev -- --release
```

Both npm scripts accept `--profile-dir` or `--trial-profile` with an absolute path. They still accept `--native` as the first option. If Cargo or a dependency is missing, the command stops. Quit the native app and run `npm start -- --electron` from a shell with Rust selectors unset to open Electron with its usual profile. Changes made in a separate native profile stay there.

## Choose the host

The npm Rust launch and `cargo native` select the built Rust host and native mode themselves. The following selectors apply to a direct, unbundled desktop binary or an explicit Electron development launch.

| Development launch | What runs |
| --- | --- |
| No host selector | The existing Python server |
| `VARIANT1_RUST_HOST` set to the absolute executable | The Rust host owns the desktop lifecycle and public API. One private Python service handles the existing application. The Rust host serves history, search and work inspector queries from the same stores. |
| The same executable with `VARIANT1_RUST_HOST_MODE=native` | The Rust host opens its own services directly. A CPython worker starts when a chat first executes code. There is no Python service adapter. |

The Rust desktop can also launch the Python server directly for compatibility
checks. Both that path and the Rust adapter use the checkout’s
`backend/.venv`. Install the full backend dependencies to use either path.
Their server processes ignore inherited `PYTHONHOME`, `PYTHONPATH`,
`PYTHONSAFEPATH`, `PYTHONEXECUTABLE` and `__PYVENV_LAUNCHER__`.
Your shell settings stay unchanged.

In a native source launch, the standard notebook, mutation, extension and
speech workers ignore the two interpreter overrides `PYTHONEXECUTABLE` and
`__PYVENV_LAUNCHER__`. The mutation worker starts in Python’s isolated mode.
A custom notebook executable keeps its own launch settings.

The explicit mode `adapter` has the same effect as leaving the mode unset with the Rust executable selected. A startup error or an unavailable native operation does not retry the request through another host. Packaged Electron launches ignore the development executable selector.

Build the native desktop and host from the same revision. On every connection
the desktop checks the server’s first message against the launch record.
The server must report that it is ready and return the same version and
instance ID. Native sessions must also match the requested trial mode and
window role. A detached window must name the selected chat. An older server
that omits the instance ID cannot complete this check. If the desktop cannot
connect after an update, quit the previous app and check both build versions
before reopening the profile.

After switching back to Python, open a new review in the current app.
Python rejects native approval fields on operations it cannot verify,
including terminal controls, provider sign-in and reviewed dictation.
Check the previous operation’s result before trying again.

On Windows a checkout may use the [CPython virtual environment launcher](https://github.com/python/cpython/blob/3.13/PC/venvlauncher.c) at `backend/.venv/Scripts/python.exe`. It can start a separate Python process and wait for it. In that case the source adapter verifies the host, launcher and server relationship before accepting the server's PID. It keeps both process handles and stops forwarding when either process exits. If startup cannot verify the relationship, check the checkout's virtual environment before retrying. The packaged native host runs without this adapter.

In a source checkout, native and native-trial startup check for the Python cell and mutation worker entry points under `backend/kernel_runtime`. They can start without `backend/server.py`. Keep the worker sources and the Python environment available for agent execution. The compatibility adapter still starts `backend/server.py`, and the packaged native host uses its verified worker bundle.

The native mode requires a separate absolute `VARIANT1_DATA_DIR` when starting the executable directly. The [native desktop](NATIVE_DESKTOP.md) supplies one from its own profile configuration. The application root is the checkout with `backend/.venv`. The host opens the chat, work, kernel ledger, artifact and execution stores below the profile's `data` directory. It reads `config/llm_config.json` from that profile. The starting directory of an unbound chat is the profile directory unless an existing absolute `VARIANT1_PROJECT_ROOT` selects a project. Changing a chat's project retires its old interpreter before committing the new binding.

Leave the normal app profile untouched for development. The Rust host reads and writes existing SQLite formats. Opening a store can run recovery. Never open one profile with concurrent hosts. Quit the development app before switching modes. Unset the selectors and launch normally to return to the existing server. Switching hosts ends live Python state. The chat transcript and ledger survive in their profile. An uncertain cell outcome needs inspection before any manual retry.

Opening the same profile again in the same desktop mode asks the current window to come forward. A trial and a regular session are separate modes. Close the first window before switching modes. The desktop holds `desktop.window.lock` until its window exits, including while the backend reconnects. Empty `desktop.*.lock` files coordinate the request without passing command arguments or opening the backend connection record. Leave these files in place after a crash. The operating system releases the locks when the processes exit.

Each host takes exclusive operating-system locks in the profile before setup, recovery or publication of a connection record. The adapter parent holds `data/.host-lifecycle.lock` and its Python child holds `data/.host-writer.lock`. The standalone hosts hold both. The files stay in place after shutdown or a crash. Leave them in place when restarting. If startup reports an existing owner, quit the other host and its worker processes before retrying. Startup also checks the kernel locks of older releases. Since those releases do not take the new locks, finish shutting them down before starting an upgrade.

If the desktop and host both exit unexpectedly, reopen the native desktop with the Rust host. When a private `backend.json` remains, the desktop supplies its SHA-256 digest. The Rust host checks the file again under the profile locks, verifies that the old processes have exited or their IDs were reused, then publishes a fresh token. An unreadable, changed or ambiguous record blocks this recovery. Keep the profile and its connection file private. A direct Python desktop launch does not perform this recovery.

After changing hosts, open **Context → Tools** in an affected chat. The first native turn may need **Update catalog**. Returning after changes in Python may require **Repair catalog**. Read the consequences before confirming. A rejected message stays out of the conversation and never reaches the provider. Send it again after the review. The [handoff tests](../backend/tests/test_rust_host_profile_handoff.py) exercise both directions with a disposable store, including a moved installation when the packaged worker is selected.

## Inspect a stopped profile

Quit both hosts. Keep a backup and use a disposable copy for migration trials. From a source checkout, the following command builds just the host and inspects the named profile. It skips the worker probe and desktop startup. Supply absolute paths outside the checkout.

```sh
cargo native --check-profile "/absolute/path/to/profile-copy"
```

If you already have the host executable, run it directly.

```sh
variant1-host --check-profile "/absolute/path/to/profile-copy"
```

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

For a closer check, append `--verify-upgrade`. The host copies each existing database into a separate temporary SQLite database, runs the same schema changes used during native startup and checks database integrity and references. It compares saved records including messages, branch heads, input tickets, job identities and states, settlement receipts, cell history and saved checkpoints. For an existing agent snapshot database it checks the active thread heads, writes a test checkpoint to the temporary copy, verifies its contents and rolls the transaction back. For the execution store, it rehearses recovery of unfinished terminals and processes in a transaction on the copy. It rolls back the transaction without looking up a process or sending a signal. For tool receipts it verifies that startup can mark unfinished operations as having an unknown effect on the temporary copy. It rolls back the change without running any tool. SQLite may use temporary disk space for large stores. The copies close and disappear before the command returns.

The `verified_upgrades` list names the stores that passed. When you combine `--verify-upgrade` with `--verify-copy`, both the source and the backup must pass. An empty list means the profile contains no databases to test. A failure such as `work_upgrade_failed` identifies the affected store without revealing its contents. Preserve the original profile for the previous host. A successful schema check still leaves startup recovery, account access and rollback to be tested separately.

| Result | How to proceed |
| --- | --- |
| `ok` (exit 0) | The inspected files passed these checks. Verify the actual handoff and rollback separately. |
| `review` (exit 0) | Inspect the warnings. Check ownership on legacy copies without both locks. Review credential access, unfinished work, pending replies and uncertain effects before switching hosts. |
| `blocked` (exit 1) | Stop. A host may still own the profile, a store may need recovery, or the format may be unsupported. For a pending SQLite journal, let the original host finish recovery and shut down cleanly before making a fresh copy. Preserve all sidecar files. |
| Exit 2 | Check the options and supply absolute paths. |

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

When `--verify-upgrade` finds work to recover or jobs in the queue, `work_recovery` previews the current startup reconciliation in a transaction on the temporary database. The host rolls it back before comparing the original records. `queued_jobs` includes jobs available later. `queued_automations` is the subset submitted for automation. These counts exclude cancellation requests. A job still needs an available handler and permission to run. `unknown_effect_jobs` and `recovered_operations` count interruptions with an uncertain result. Inspect the original result before considering any repeat. The check never starts the scheduler or delivers outbox messages.

If you see `review_job_ownership`, inspect `work_recovery.host_review` for each stopped profile. The Python host handles `python_install`, `python_recipe` and `python_extension`. An `unmatched_child` has no native assignment. A `conflicting_child` shares an identifier with a different assignment. Check the child and job records before deciding which host can safely proceed.

The `python_automation` group counts jobs with a saved completion reference or a final status from Python. The Rust scheduler leaves these jobs for Python to finish recording. A retry that was reserved but never started appears under `continuation` after the reservation expires. An interrupted running attempt stays uncertain. The check reads the job record only. A reference can be missing its file, and the count cannot establish whether a notification arrived. Inspect the original history and delivery records before reopening a profile. Starting Python can publish a saved result and send a notification. Do not rerun the task to recover its history.

Each group counts first attempts (`queued`), resumed attempts (`continuation`), and later attempts (`retry`) separately. All three can include future work. The `held` count covers waiting, paused, leased or running jobs, cancellation requests, retired chats and exhausted attempts without a continuation. The counts describe the rehearsal and grant no permission to run. Matching conversation histories can still have different queues. Keep both profiles stopped until you have checked the work and its effects. Opening the previous desktop normally selects its original profile.

Review `local_model_prewarm` and `managed_search_autostart` before opening the copy. These settings can start local processes. The `messaging_enabled` warning indicates a saved preference. Connecting still requires explicit activation and credentials.

Check `model_recipe_autostart` before returning to the Python host. The `autostart_recipes` count includes every saved model recipe marked for automatic launch. The native host keeps those settings without starting the recipes. Python considers the first enabled recipe and checks its destination before launch. An older remote recipe may need a fresh review. Inspect its server and credential choice before launching it manually or turning automatic launch off and back on. If `review_inference_recipes` appears, the check could not interpret the saved flags and omits the count. An unreadable file or invalid JSON stops the check or copy with `inference_recipes_unavailable`. Keep the original profile intact and inspect the file in a separate backup before retrying.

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

### Copy data from an installed Electron app

Quit both apps and stop other writers. Keep a separate backup. Use the installed Electron app’s user data directory, which contains `config` and `data`. Choose a new private destination outside the source and both installations.

The host inside a [verified staged application](#test-a-relocated-installation) can check and copy the data offline. The commands below use macOS paths. On Linux or Windows use `bin/variant1-host` or `bin/variant1-host.exe` in the staged application. Run from outside the installation.

```sh
HOST="/absolute/path/to/VARIANT-1.app/Contents/Resources/bin/variant1-host"
SOURCE="/absolute/path/to/Electron user data"
TRIAL="/absolute/path/to/new-copy"
"$HOST" --check-electron-profile "$SOURCE" --verify-upgrade
"$HOST" --copy-electron-profile "$SOURCE" "$TRIAL"
"$HOST" --check-electron-profile "$SOURCE" --verify-copy "$TRIAL" --verify-upgrade
```

Review each report before continuing. From a checkout, `cargo native` accepts the same options in place of `"$HOST"`. Inspection and copying start no desktop, service, model or worker.

The `electron` scope lists the application directories found in the source. It selects `config`, `data`, `models`, `attachments`, `artifacts` and `terminals`. These can contain saved credentials, browser state, private files and model weights. Other top-level entries, including Electron’s Chromium caches, logs and installer runtimes, stay in the original. The `electron_runtime_excluded` warning identifies an excluded runtime directory. Links and unsupported files inside the selected directories block copying. Verification compares these directories against the entire destination.

If the report says `electron_owner_unverified`, Electron’s instance lock or socket is still present. Quit the app fully and check for other instances before trying again. Preserve the ownership files. A missing lock alone cannot prove that all writers have stopped.

After verification, [open the copy in trial mode](#open-a-copy-with-background-work-paused). Quit the trial before comparing the saved history.

```sh
"$HOST" --check-electron-profile "$SOURCE" --verify-history "$TRIAL"
```

### Copy an Electron development profile

When you run the Electron app from source, it can keep its data in the checkout. Quit both apps, stop any other writers and keep an independent backup. From that checkout, use these commands with a new private directory outside it.

```sh
cargo native --check-development-profile --verify-upgrade
cargo native --copy-development-profile "/absolute/path/to/trial"
cargo native --check-development-profile --verify-copy "/absolute/path/to/trial" --verify-upgrade
```

The development copy includes the existing `config`, `data`, `models`, `attachments`, `artifacts` and `terminals` directories. These can contain private credentials, files and model weights. The report identifies the scope as `development`. Verification checks the selected source directories against the **entire** destination, including empty directories. Extra destination files fail the comparison.

Source files outside those directories, logs, `.env`, installed runtimes, dependency caches and external projects stay where they are. The report lists the directories it found. A `development_runtime_excluded` warning means a local `runtime` entry exists. The copy skips it, including any installed engines and virtual environments. Back up anything you need from those locations separately. Review warnings about custom paths, external resources and saved credentials before opening the trial. A symlink or linked file within the selected data can block the copy.

After a successful comparison, follow [Open a copy with background work paused](#open-a-copy-with-background-work-paused). After quitting, use `cargo native --check-development-profile --verify-history "/absolute/path/to/trial"` to check conversation continuity. The normal launcher still refuses to use the checkout as a native profile.

### Create a trial copy

Quit both hosts. Choose a **new** directory name in an existing private location outside the source profile and checkout. Keep it separate from both apps’ default profile folders, even on a machine where the apps have never run. A regular launch could open a copy stored there and resume its queued work. The copy commands refuse the known default folders, their parents and folders inside them. If you configured a custom startup directory, choose a separate location for the copy as well.

The copy includes private settings, stored keys, chat data, attachments and any models inside the profile. Check the free space first.

```sh
cargo native --copy-profile "/absolute/path/to/source" "/absolute/path/to/new-copy"
```

The host executable also accepts `--copy-profile SOURCE NEW_COPY`. It inspects the source under its existing locks, stages the files beside the requested destination, verifies the staged copy and publishes it without replacing an existing entry. A remaining connection record blocks this operation. Reopen the original host and quit it cleanly before trying again. The command leaves the source and launch settings alone.

Check for `created: true` and `verified_copy` in the `variant1.profile-copy.v1` report. If it reports `copy_durability_unconfirmed`, check whether the destination exists and verify it separately. On Windows the new directory inherits permissions from its parent. A forced exit can leave a private staging directory beginning with `.variant1-profile-`. Keep those files private too.

A `managed_worktree_paths` warning means the coding store still contains absolute locations of worktrees that have not been retired. A byte-identical backup preserves those locations. Run `--check-profile` with `--verify-upgrade` on the proposed destination before launching it. For `coding_worktree_location_conflict` or `copy_worktree_location_conflict`, keep the original profile and Git directories together. Finish or retire the worktrees from their original owner before making a portable copy. The check leaves Git and all project files untouched.

Review any warnings before opening the copy. In particular, `pending_receipt_confirmation` means a completed run has a saved settlement and a checkpoint to reconcile. Use the recovery control for the existing answer. Do not send the prompt again.

This command copies local data. It leaves absolute references to external projects and services unchanged. Opening a copy can resume scheduled work and reach those same resources. Use an isolated environment and check those settings before a trial. Keep a separate backup for rollback.

### Check a copy before a trial

Create an independent, private copy while both hosts are stopped. Before opening the copy, compare its contents with the source.

```sh
cargo native --check-profile "/absolute/path/to/source" --verify-copy "/absolute/path/to/copy"
```

Both directories must pass inspection. The comparison reads every regular file, including local models and private settings. It checks relative names, directories including empty ones, lengths and file bytes. The `verified_copy` field reports file, directory and byte counts. Review any warnings on the source, particularly missing ownership locks. No file contents, paths or digests appear in the report.

An unavailable copy, differences, overlapping trees, links, special files or a detected concurrent change block verification. Keep both hosts closed until it finishes. The check does not validate permissions, extended attributes or references outside the profile. Restrict access to the copy separately.

Use the disposable copy for the trial. Quit the native app and [compare the two stopped profiles](#return-to-the-previous-app) before returning to the prior app.

To check whether the old model credentials can be opened, explicitly add `--verify-model-key "/absolute/path/to/secretstore.key"` on macOS or Linux. Use the private key file from the original installation. On Windows run as the original user and add `--verify-model-key current-user` to use that account's DPAPI protection. Never supply a key value. This optional check decrypts the saved model keys, pool entries and OAuth access and refresh tokens in memory. It never copies a key, enables access or tests the account online. It does not check messaging credentials.

`model_key_check` reports `verified` if every stored token opens and `no_saved_tokens` when no tokens were available to test. A missing key, unreadable token or unsafe file blocks verification. A successful check still requires a separate review of credential access.

### Open a copy with background work paused

Use a verified copy in an isolated environment for the first launch. Keep the original closed. Give the source launcher the absolute path of the existing copy.

```sh
cargo native --check --trial-profile "/absolute/path/to/new-copy"
cargo native --trial-profile "/absolute/path/to/new-copy"
```

The first command checks the trial path before testing the worker or building the desktop and host. It rejects the regular app profiles, the checkout, and their parents and subdirectories. It does not open the copy or verify its contents. Use [the profile comparison](#check-a-copy-before-a-trial) to check the data.

For a [staged native application](#stage-a-private-native-application-with-cargo), quit the running app and start the desktop executable directly. For example, on macOS run the following command.

```sh
"/absolute/path/to/VARIANT-1.app/Contents/MacOS/variant1-desktop" --trial-profile "/absolute/path/to/new-copy"
```

On Linux and Windows the executable is `variant1-desktop` or `variant1-desktop.exe` at the root of the staged application. Supply the same arguments. The bundled desktop rejects unrecognized options before opening a profile. Unset `VARIANT1_NATIVE_DATA_DIR` or make sure it matches the argument exactly.

Both desktops require an existing trial directory outside the checkout or installation and separate from the usual app profiles. Use the directory itself. A link or a path containing `..` will be refused. The argument selects a directory for this launch. It cannot prove that the directory is a backup. Verify the copy before use.

The Rust host repeats the profile checks before taking ownership, even when started directly. A trial path cannot be a regular app profile, its parent or a directory inside it. The trial host accepts only the copy’s own `backend.json` for its port record.

The trial host ignores environment overrides for model and service keys, key creation, the Google OAuth client and the default project. It honors credential access saved in the copy. A chat without a selected project starts in the copy.

The native launchers clear inherited storage selectors for trials. A directly started trial host also refuses alternate conversation, work, agent, terminal, coding, browser and automation paths before taking ownership. Use the standard locations in the copy. If the original used custom paths, verify that the data you need is present before you try the copy. A regular source launch can still use its supported overrides.

Both desktops check that the host reports a paused scheduler before connecting. Look for **Trial profile · Background jobs paused**. The trial leaves queued work, expired job leases and the outbox for a later normal startup. It blocks new job submissions and changes to automations. It also skips pending deletion cleanup, Git worktree reconciliation, messaging links, peer discovery, local model prewarming and managed search autostart. The launcher clears inherited credential, project and database selectors. The profile can still contain its own saved credentials.

**The copy is writable.** The host can migrate its databases, reconcile session state and save new turns. Inspect the active model, projects and tools before sending a message. An explicit turn or service action can still use a provider, launch a process, run code or change external files. Use `--check-profile` for offline inspection with no running host.

Repeat `--trial-profile` on every trial launch. This option does not change saved startup preferences. A normal launch, including `--profile-dir`, can process due jobs and activate the saved settings. Quit the trial before opening either profile again.

### Compare chat history after a trial

For a window with a summary of both profiles, quit both apps, then run `cargo native --compare-profiles` or `npm start -- --native --compare-profiles`. For a [staged application](#stage-a-private-native-application-with-cargo) pass `--compare-profiles` as the only argument to `variant1-desktop`. On macOS the executable is inside `Contents/MacOS`. The comparison window opens without starting a chat service or choosing either profile.

Select the original profile type and the two folders. For the development profile, use a source build from the original checkout. The checkout supplies the original path. Choose **Compare** to run the history, receipt and upgrade checks on the stopped profiles. Keep both folders intact. A comparison reflects the time of the check. Repeat it if either profile changes.

The window shows retained and additional records and separates the warnings for the original and the trial. A dash in the retained column means the original had no such receipt table. Matching counts alone cannot establish that settings, pending inputs or queues match, or that an external action was delivered. The window cannot merge profiles or start one of the apps. Use the command below to see the wider inventory and machine-readable report.

The comparison includes a separate `trial_profile` report for the stopped trial. If it has warnings, the overall status changes to `review` and includes `trial_needs_review`. Check the trial's own task counts, startup settings and pending work before opening it normally. The top-level store counts still describe the original. The optional credential check applies only to the original.

On either profile, `absolute_local_model_path` means a saved GGUF or projector path stays fixed when you move the directory. Select the model in the copy if necessary. `review_local_server` means the settings refer to a separately running server or an alternative runtime. Confirm the target in the app before sending text. These checks read settings only and never probe a model server.

Keep the original profile unchanged. After using the trial copy, quit both apps and run the following command. Put the original first and the trial second.

```sh
cargo native --check-profile "/absolute/path/to/original" --verify-history "/absolute/path/to/trial"
```

The host opens temporary copies of the two conversation databases. It checks that every previously live branch still belongs to the same chat, its old head remains reachable and the saved nodes, edges and turn records are unchanged. New chats and new turns are allowed. The `verified_history` field reports counts, including how many branches advanced. A successful check prints no conversation text or identifiers.

If the check reports `history_unavailable`, confirm that the directories are separate, both apps are closed and both profiles contain readable conversations. For `history_unverified`, keep both profiles and inspect the differences. Rewinding or deleting a branch can cause this result even if the change was intentional. Never overwrite a newer profile with its earlier backup.

The `verified_receipts` counts cover the original run settlements, budget events, budget charges, tool admissions and tool outcomes in the stores present before the trial. The host compares the original records by their stored keys and allows new entries. A `receipts_unverified` result means it could not confirm that those earlier records are intact. Keep both profiles for review. An intact receipt does not prove the outcome of an external action.

Read `trial_additions` to see what would stay behind if you went back to the original. It counts extra live branches, nodes, edges, turns and rows in each available receipt table. For example, a conversation started in the trial can increase `trial_additions.live_branches` while `verified_history.extended_branches` stays at zero. A receipt table created during the trial contributes its full count. A missing field means the table was absent from both inspected stores. A zero count covers only that category.

Use `--verify-copy` before a trial for file equality and `--verify-history` afterward for conversation and receipt checks. External files, credentials, projects, job state, pending inputs and mutable chat settings are outside the history check. You can combine either option with `--verify-upgrade` to check the other supported stores.

### Return to the previous app

**Electron opens its usual profile.** An installed app uses its own user data directory. Running `npm start -- --electron` from the checkout normally uses the Electron development profile. Neither launch imports changes from a native trial. The trial flag applies only to the native app.

1. Quit both apps and keep independent backups of both current profiles. Include external project files in your backup plan. Check whether a login item could restart the previous app.
2. Compare the current original against the stopped trial. Choose the command for the original profile. For an installed Electron app, use the same trusted host and paths as in [Copy data from an installed Electron app](#copy-data-from-an-installed-electron-app).

   ```sh
   "$HOST" --check-electron-profile "$SOURCE" --verify-history "$TRIAL" --verify-upgrade
   ```

   For the development profile, run this from the original checkout.

   ```sh
   cargo native --check-development-profile --verify-history "/absolute/path/to/trial" --verify-upgrade
   ```

3. Read the status and warnings for both profiles. A successful comparison shows that the trial retained the checked original records. It allows new work in the trial. Check pending inputs, changed settings, files, jobs and delivery status separately. If the copies diverged or a delivery is uncertain, keep both and reconcile the outcome before retrying anything.
4. To revisit the trial, use the same native `--trial-profile` path. To resume the original, first review its [startup settings](#review-what-can-run-after-startup). Starting Electron can resume queued work and network services. Keep the trial closed and launch the original app as usual. Never copy one profile over the other or submit a task again just because its reply is absent from the original.

## Stage a private native application with Cargo

On Windows x64, a verified stage and its external record are inputs to the
[native MSI builder](WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi).
The installed managed browser uses a separate verified executable directory
per local session so Chromium can write diagnostics without changing the installation.

From the checkout, use a trusted [frozen CPython worker](NATIVE_WORKER.md) for this platform and version. Keep `variant1-worker.json` and the entire `_internal` directory beside the worker executable. Choose a new absolute output path under an existing private directory. On macOS the name must end in `.app`.

```sh
cargo native --stage "/absolute/path/to/VARIANT-1.app" --worker "/absolute/path/to/bin/variant1-worker" > "/absolute/path/to/stage.json"
```

Cargo builds the release host and the bundled desktop offline using their lockfiles. The host checks the worker manifest, copies the executables, runtime and required resources into a temporary directory, and verifies the copy before publishing it. An occupied output path stops the operation. No application, profile or service starts during staging.

To include the managed browser, append `--managed-browser` to the command. The checkout must already contain the pinned Playwright wheel in `backend/.venv` and the matching browser files in `backend/.playwright-browsers`. The host checks the driver against the wheel’s `RECORD` and copies only the required platform directories for Chromium, the headless shell, ffmpeg and, on Windows, winldd. Missing or mismatched files stop the build. This option never downloads or launches the browser.

To include a trusted local desktop driver, append `--desktop-driver`. This option works independently of `--managed-browser`. It requires `bin/cua-driver/VERSION` to match the pinned version. On macOS the host checks the full `CuaDriver.app` signature, identifier and signing team before and after copying. On other platforms it checks the executable and records its digest. Staging and installation inspection never start the driver or request OS permissions.

Keep the `variant1.installation-stage.v1` JSON report with the build records. Compare all digests, including `managed_browser_sha256` and `desktop_driver_sha256` when selected, with trusted inputs and repeat the installation check after moving the application. Distribution signing, updates and OS permissions are separate steps.

### Stage existing native executables

Use a trusted Rust host, a desktop built with `--features bundled` and a frozen worker from the same build. Set `HOST`, `DESKTOP` and `WORKER` to their absolute executable paths. Choose a new absolute application path in `APP` and a new report path outside the app in `RECORD`. Run the host directly. The packaging flags are unavailable through `npm start` and `npm run dev`.

```sh
(
  set -euC
  "$HOST" --stage-installation --desktop "$DESKTOP" --worker "$WORKER" --out "$APP" > "$RECORD"
  "$HOST" --verify-installation "$APP" --record "$RECORD"
)
```

For the managed browser, include `--managed-browser-from "$PWD"` in the staging command from the checkout root. For the optional desktop driver, include `--desktop-driver-from "$PWD/bin/cua-driver"`. These options select existing files. Staging requires no Node command, Python server or running desktop.

Choose all components before staging. Adding a browser or driver later changes the installation tree and invalidates the recorded digest. To change the selection, stage a **new application** with a **new report**. Keep the earlier app and report together for rollback.

## Inspect a staged installation

Keep the original staging report outside the app in a trusted location. After moving the app, verify it before first launch from the same trusted source revision that built it.

```sh
cargo native --verify-installation "/absolute/path/to/moved/VARIANT-1.app" --record "/absolute/path/to/stage.json"
```

The checkout builds a local verifier. It reads the staged files without starting any program from the app or opening a user profile. On Linux and Windows, pass the installation directory containing `bin`. On macOS, pass the `.app` directory. A successful `variant1.installation-verification.v1` report has `status` set to `ok`.

The verifier compares the original component digests and `tree_sha256`, which covers relative names, entry types, file contents and link targets. Even adding a file changes the result. Permissions and extended attributes are outside the digest. On macOS and Linux, staging and verification separately require the desktop, host and worker executables to allow execution by the current user and to have neither the set-user-ID nor the set-group-ID bit. The desktop checks the host and worker again before starting the host. Keep the app closed during verification. Use a fresh staging report if the old one predates the tree digest. This comparison depends on a trustworthy original record and does not authenticate the publisher.

### Install and return to a private build on macOS

Installing a private Rust app leaves existing Electron installations unchanged. Keep the frozen CPython worker inside each native app.
Its notebook and extension roles remain part of the native build.

Install and update the Rust app manually. Keep each trusted `.app`, the
external staging report, the matching host used to verify it and their recorded
hashes together in separate build folders. The earlier app is the fallback.
The existing Electron DMG, ZIP and release-page update check belong to the
Electron desktop and its Python server. The native app uses its own profile and
has no release feed.

#### Build and verify a native macOS ZIP

Choose a fresh directory under a private, existing folder. Use a resolved
absolute path, such as one under `/private/tmp` on macOS. With a matching
[frozen worker](NATIVE_WORKER.md#build-in-a-private-directory), run this
from the checkout root.

```sh
OUT="$(pwd -P)/out"
mkdir -p "$OUT"
cargo native --archive-macos "$OUT/native-build" --worker "$WORKER"
```

Append `--managed-browser` or `--desktop-driver` to include the same
[optional components](#stage-a-private-native-application-with-cargo) as
`--stage`. The command builds the optimized host and bundled desktop, stages
the app, runs `ditto` and extracts the ZIP. A private copy of the standalone
host must match the staged host digest before it verifies either app.
The command checks the app and ZIP again before moving the result
to the requested directory. An existing file, link or directory blocks the
move. No profile opens.

The directory contains `VARIANT-1 Native.app`, `stage.json`, the ZIP and
`archive.json`. The filename includes the full preview version, architecture
and a prefix of the app tree digest. The archive report gives the ZIP name,
byte count and SHA-256 together with the stage, host and app hashes.
Keep that report with the trusted build records. Retain the matching
standalone host separately before rebuilding. In a standard checkout it is
`target/release/variant1-host`. This command does not sign, notarize or
publish a release. Signing changes files and requires fresh verification
of the final bytes.

#### Use a verified build

Set `ZIP` and `RECORD` to the absolute paths of the ZIP and `stage.json`.
Use the independently saved ZIP digest and host for these checks.

1. Quit both apps. Compare `/usr/bin/shasum -a 256 "$ZIP"` with the saved hash
   before unpacking. Choose a new, empty `DEST` folder and run
   `/usr/bin/ditto -x -k "$ZIP" "$DEST"`. Move the **whole app** into a
   new private build folder. Keep the previous app intact. Cancel if Finder
   asks to replace or merge an existing app.
2. Check the final app with the matching trusted host from **outside** the app.
   Use the [installation check](#inspect-a-staged-installation) and compare
   `version`, `tree_sha256` and the component hashes with the saved record.
   Both macOS version fields omit the prerelease suffix. Different builds
   can have the same version. Stop on any mismatch or incomplete copy.
3. Make and [verify a trial copy](#check-a-copy-before-a-trial) of the stopped
   profile. For an [installed Electron profile](#copy-data-from-an-installed-electron-app),
   use the Electron-specific copy and comparison commands. To choose this exact
   build and copy, run `"$APP/Contents/MacOS/variant1-desktop" --trial-profile "$TRIAL"`
   with the new app's absolute path and the verified trial directory. Repeat the
   flag on each launch. An ordinary Finder launch can resume background work in
   the default native profile.
4. To return, quit both builds, keep backups of both profiles and
   [compare the stopped profiles](#compare-chat-history-after-a-trial).
   Verify the earlier app against its own record. To resume your original
   profile, open that app with its original settings. Any work done on the
   trial stays in the trial. Do not overwrite newer data with an older backup
   or repeat an action whose outcome is uncertain. If either app was only
   partly copied, keep both folders until a complete copy verifies.

### Rehearse a manual macOS update

On Apple Silicon, use the [full backend test environment](SETUP.md#use-the-full-development-environment)
and two trusted, staged apps with distinct host and installation hashes. Keep
their reports and standalone host binaries outside the apps. Use canonical
absolute paths for all inputs and the output folder. On macOS, use
`/private/tmp` and `/private/var` in place of their shorter aliases.
Choose a new report path on a private volume. Allow room for one ZIP,
one full extraction, temporary copies and test profiles. Use the same APFS
volume for the earlier app and temporary directory so the earlier app can be
cloned.

```sh
backend/.venv/bin/python -IB scripts/test-native-macos-install.py \
  --previous-app "$PRIOR_APP" --previous-record "$PRIOR_RECORD" \
  --previous-host "$PRIOR_HOST" --previous-host-sha256 "$PRIOR_HOST_SHA" \
  --previous-tree-sha256 "$PRIOR_TREE_SHA" \
  --candidate-app "$APP" --candidate-record "$RECORD" \
  --candidate-host "$HOST" --candidate-host-sha256 "$HOST_SHA" \
  --candidate-tree-sha256 "$TREE_SHA" \
  --candidate-zip "$ZIP" --candidate-zip-sha256 "$ZIP_SHA" \
  --with-handoff --out "$RESULT"
```

Use the ZIP and its lowercase SHA-256 from the trusted `archive.json` to
test that exact build. The script checks the original and an independent
copy. Omit both ZIP flags to let it build a temporary ZIP from the candidate.

The test checks a clean install, refuses damaged archives and mixed records,
simulates cancellation and verifies recovery between the two moves during
both replacement and rollback. It uses the same disposable installation path
throughout. With `--with-handoff` it also runs both packaged hosts
and their own CPython workers against a loopback model. It checks a saved chat,
receipts, attachments, duplicate submissions and one cell effect per build.
The test compares the stopped synthetic profiles while the app is absent
and after recovery. The original and a pre-return backup must stay unchanged.
The test deliberately exercises opening a newer **disposable** copy in the
older host. Check real data separately.

Keep the report and its printed SHA-256 for each run. Use a separate
output path for each pair.

- **Same-version replacement.** Use two builds with different host and
  installation hashes but the same full version. Expect `same_version`
  to be `true`. This tests replacing an app by hand and returning to the
  earlier build. It cannot show that a newer version was selected.
- **Private prerelease upgrade.** In an isolated copy, give the candidate a
  distinct, higher test prerelease version. Keep the root package and lockfile
  versions consistent and align the Python server version if testing that
  server too. Build a new release host and [freeze its worker](NATIVE_WORKER.md#build-in-a-private-directory)
  from the same inputs. Stage the whole app and keep its new record. Do not edit a
  finished package or worker manifest to simulate an upgrade. Use the last
  verified build as the previous app. Expect `same_version` to be `false`.
  Check `previous.version` and `candidate.version` against the two intended
  versions in order. A private test version is only for local rehearsal.

The test uses the supplied packages in order. It never ranks versions, checks
a feed, mounts a disk image or installs into the system Applications folder.
The test also leaves publisher identity, Gatekeeper and Finder launch untested.
Use the [desktop checks](#rehearse-a-release-on-a-desktop) to exercise windows
and relaunches. Neither rehearsal changes the launch default.

### Inspect components from a trusted app

Use the host inside the [staged native app](NATIVE_DESKTOP.md#stage-a-private-native-build). Run this from outside the installation before opening a profile. On macOS the host is under `Contents/Resources/bin`. On Linux and Windows it is under `bin`.

```sh
"/absolute/path/to/bin/variant1-host" --check-installation
"/absolute/path/to/bin/variant1-host" --check-installation --desktop-sha256 "$EXPECTED_DESKTOP_SHA256"
```

Use the lowercase SHA-256 of the desktop executable from the trusted build record. The first command reports `review` with the observed desktop digest. The second reports `ok` only when the expected desktop digest matches and the remaining checks pass. A mismatch, a missing component or a damaged worker blocks the check with exit code 1. Invalid arguments return 2.

The `variant1.installation-check.v1` report includes the host, desktop, worker and runtime digests. Compare these against the build records. The host checks the bundled version, worker protocol, required roles, source contract, frozen payload and eight shipped resources. It never starts the UI, worker or server. Verify platform signatures separately and run a relocated launch test. Optional browser and desktop drivers have their own checks.

For a bundled Playwright runtime, compare `managed_browser_sha256` against your trusted staging report. The check also verifies the local digest file created by Cargo staging. Earlier script-built bundles can lack that file. Treat a missing digest in the report as a missing browser when the build was supposed to include one.

## Exercise the host without an account

Set up the [development dependencies](SETUP.md) and [Rust tools](VALIDATION.md#rust-kernel-supervisor). From the repository root, run these checks in a shell with the Rust selectors unset. The Node runner and the interoperability tests create disposable profiles. The native tests use scripted providers on loopback.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --release --workspace
cargo test --locked --workspace
cargo test --locked -p variant1-host -- --ignored --skip fixture_recipe
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
  node scripts/test-python.js tests/test_rust_host.py tests/test_rust_host_continuity.py \
    tests/test_rust_host_extensions.py tests/test_rust_host_media.py tests/test_rust_host_packaged.py \
    tests/test_rust_host_installation.py tests/test_rust_host_profile_copy.py \
    tests/test_rust_host_boundaries.py tests/test_rust_host_capabilities.py tests/test_rust_host_local.py \
    tests/test_rust_host_speech.py tests/test_rust_host_speech_review.py \
    tests/test_rust_host_mcp.py tests/test_rust_host_coding.py \
    tests/test_rust_host_onboarding.py tests/test_rust_host_credentials.py tests/test_rust_host_budget.py \
    tests/test_rust_host_input.py tests/test_rust_host_goals.py tests/test_rust_host_context.py \
    tests/test_rust_host_patch.py tests/test_rust_host_desktop_review.py \
    tests/test_rust_host_catalog_controls.py tests/test_rust_host_web.py \
    tests/test_rust_host_elements.py tests/test_rust_host_auto_speech.py \
    tests/test_rust_host_browser_settings.py tests/test_rust_host_child_inspection.py \
    tests/test_rust_host_execution_paths.py tests/test_rust_host_provider_recovery.py \
    tests/test_rust_host_searxng.py tests/test_rust_host_service_settings.py tests/test_rust_host_webhooks.py \
    tests/test_rust_host_usage.py tests/test_rust_host_inference.py tests/test_rust_host_recipes.py \
    tests/test_rust_host_recipe_launch.py \
    tests/test_rust_host_http.py tests/test_rust_host_http_recipes.py tests/test_rust_host_egress.py \
    tests/test_native_host_providers.py tests/test_inference_gateway_lifecycle.py -q
```

The ignored host checks need the local Python environment with SQLite FTS5 and Node. Their filter skips a subprocess entry point exercised by its parent test. The local inference tests compile a small simulator with rustc. They use disposable files and never download weights.

### Test an isolated Chromium session

With the pinned Playwright 1.61.0 wheel in `backend/.venv` and the matching Chromium builds and ffmpeg in `backend/.playwright-browsers`, run the following from the checkout. These tests create private profiles, use loopback pages and never open a personal browser.

```sh
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" VARIANT1_RUST_TEST_BROWSER=1 \
  node scripts/test-python.js tests/test_rust_host_managed_browser.py tests/test_native_external_browser.py -q
VARIANT1_TEST_PLAYWRIGHT_ROOT="$PWD" cargo test --locked -p variant1-runtime \
  --test browser_cdp --test browser_legacy --test browser_shutdown --test browser_managed \
  -- --ignored --skip relocated_installed_runtime
node --test scripts/test-stage-native-playwright.js
```

To test a relocated browser, [stage the app and browser together](#stage-existing-native-executables). Use the trusted executable paths above. Set `APP`, `MOVED` and `RECORD` to fresh absolute paths in the same private directory. On macOS both application names must end in `.app`. This example uses the macOS layout. On Linux or Windows set `APP_ROOT` to the moved installation directory.

```sh
(
  set -euC
  APP_ROOT="$MOVED/Contents/Resources"
  test ! -e "$MOVED" && test ! -L "$MOVED" || exit 1
  "$HOST" --stage-installation --desktop "$DESKTOP" --worker "$WORKER" \
    --out "$APP" --managed-browser-from "$PWD" > "$RECORD"
  mv -n "$APP" "$MOVED"
  test ! -e "$APP"
  "$HOST" --verify-installation "$MOVED" --record "$RECORD"
  VARIANT1_TEST_PLAYWRIGHT_APP="$APP_ROOT" cargo test --locked --offline -p variant1-runtime \
    --test browser_managed relocated_installed_runtime -- --ignored
)
```

### Test a relocated installation

Build the [private CPython worker](NATIVE_WORKER.md) first. Set `WORKER` to its absolute executable path next to the matching `_internal` directory.

The runtime interoperability tests switch between source and installed workers. The first filter excludes subprocess entry points exercised by parent tests and the packaged fixtures selected by the next two commands.

```sh
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime -- --ignored --skip fixture
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime --test packaged_worker -- --ignored
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime --test context packaged_context_fixture -- --ignored
VARIANT1_RUST_TEST_WORKER="$WORKER" VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
  node scripts/test-python.js tests/test_rust_host_packaged.py -q
```

The bundled [release desktop](RELEASING.md) sets `VARIANT1_RUST_PACKAGED=1` and `VARIANT1_RUST_HOST_MODE=native`. Its installation contains `package.json` with the matching app version, `config`, `bin/variant1-host`, `bin/variant1-worker` and `bin/_internal`. Windows executables have the `.exe` suffix. The installed host checks the location of its own executable, requires a live desktop owner and writes `backend.json` in a separate profile. It rejects a configured replacement worker. The kernel, mutation and plugin entry points all use the installed worker. These checks exercise a local staging layout. The published Electron startup and packaging workflows remain unchanged.

For an end-to-end test with a real window on macOS, follow the [desktop harness instructions](NATIVE_DESKTOP.md#run-the-local-fixture). The `--capabilities --browser --relaunch` combination checks two chats, execution IDs, interpreter reuse, typed file continuation, an asynchronous command, transcript restoration and isolated WebKit stores. Run `--agent-browser --relaunch` separately to exercise page handles from CPython. Use `--questions --browser --relaunch` to answer or skip an interactive question and check chat ownership. The desktop has its own Cargo workspace.

### Rehearse a return to the Python host

Use trusted local builds of the production desktop with `bundled`, the release
host and the worker you plan to stage. This check runs without a display. It starts
the checkout’s `backend/server.py` directly, copies a stopped synthetic Electron
profile, checks the copy, and runs a native trial with a loopback model. The
trial runs one CPython cell with a file effect in a temporary directory. After
a native restart the check returns to Python on the working copy, submits a
new turn and reopens it. Both hosts must reject duplicate tickets. The
original data, conversation, receipts and one-time effect are checked again.
A second copy made just before rollback lets the check compare the two
completed runs, their budget entries and the trial cell’s session-status
request and outcome after Python reopens the chat.

This fixture gives the Python server an explicit disposable data directory.
It does not switch the profile used by the Electron desktop. Follow the
[return instructions](#return-to-the-previous-app) for an actual trial.

Run it from the checkout on each platform. With `WORKER` set as above, use

```sh
cargo build --locked --offline --release -p variant1-host --bin variant1-host
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features bundled --target-dir target/bundle
backend/.venv/bin/python -IB scripts/test-native-handoff.py \
  --host "$PWD/target/release/variant1-host" --worker "$WORKER" \
  --bundled "$PWD/target/bundle/release/variant1-desktop" --out "$PWD/target/handoff.json"
```

In Windows PowerShell, run the same two Cargo commands. Set `$worker` to the
absolute worker executable path and run

```powershell
backend\.venv\Scripts\python.exe -IB scripts/test-native-handoff.py `
  --host "$PWD\target\release\variant1-host.exe" --worker "$worker" `
  --bundled "$PWD\target\bundle\release\variant1-desktop.exe" --out "$PWD\target\handoff.json"
```

Choose a new filename for `--out`. Keep the printed SHA-256 separately from
the `variant1.native-handoff.v1` JSON file.
Check the component digests against your trusted builds. Each layout should
report three turns, six messages, four loopback requests, five rejected
duplicates and one cell execution. The relocated test verifies the staged
application before and after using its host and worker. It also starts the
production desktop with two conflicting disposable profile paths. The launcher
must reject them before opening a window or changing either directory.

To also rehearse an upgrade from an earlier Rust host, add
`--previous-host "$PRIOR_HOST" --previous-host-sha256 "$PRIOR_SHA256"`.
Use an absolute path to a trusted earlier host and its independently recorded
digest. The earlier executable must support source launches in this checkout
and use a compatible tool catalog. Each layout gets both its usual Python
handoff and a separate disposable profile for the earlier Rust host. The old
host creates a chat, the candidate extends a copy, then the old host reopens
that copy and adds another turn. The candidate runs from source and from the
relocated package. In these two checks the earlier host runs from source.

For two additional handoffs, keep a trusted staged copy of the earlier
application and its original [staging record](#stage-a-private-native-application-with-cargo)
outside the app. Keep the earlier host executable used for verification
outside the app too. Add these flags to the earlier-host command.

```sh
--previous-app "$PRIOR_APP" --previous-record "$PRIOR_RECORD" \
  --previous-tree-sha256 "$PRIOR_TREE_SHA256"
```

Use absolute paths and the independently saved `tree_sha256` for this
exact earlier installation. The external host verifies the entire earlier
package before and after each handoff. The package’s own host creates
the chat and opens the copy after the candidate releases it. The candidate
and the returning app each run one cell using their own workers. The two
separate effects must each occur once. Expect five loopback requests for
each of these profiles. Keep the report outside both packages and test
installation and updates separately.

Add `--managed-browser` to stage the checkout’s local Playwright and Chromium
files in the production app. The handoff checks the installed files after
relocation and records their digest. It does not start a browser or install
dependencies. Run the desktop checks below to exercise browser controls.

On a machine with a graphical session, add `--production-startup` to the
handoff command to open the relocated production desktop. The test creates
a new temporary home and two empty profiles. It launches each profile
twice, checks the desktop's connection to the matching Rust host and verifies
that background scheduling runs only in the regular profile. The first
launch ends abruptly. The second must exit cleanly. On Windows the test
requests one ordinary close of the test desktop's main window. It fails if
it cannot identify that window or the desktop stays open. On macOS and
Linux the test sends SIGINT. Each time the host must stop and remove its
port record. Leave the test windows alone until they close.
The next test covers window interactions.

Add `--first-launch` with `--production-startup` for two more launches from
a disposable home. The fixture omits `VARIANT1_NATIVE_DATA_DIR` and starts
the executable from an unrelated directory. It checks that the first
regular launch creates the expected native profile and that the next one
retains the same chat. Both runs leave the simulated Electron profiles
unchanged. These checks cover the relocated executable. Test the platform
installer and normal OS launch shortcuts separately.

Add `--second-launch` with `--production-startup` to check a second
invocation while each desktop is connected. The same profile and mode
must acknowledge the focus request, retain the original host and keep
the existing connection. A switch between trial and regular mode must be
refused. The fixture checks the acknowledgement. Verify separately that
the operating system raises the existing window.

### Rehearse a release on a desktop

Run this check on each target platform using a graphical session, a local
[source environment](SETUP.md#rust-desktop-and-host) and a matching
[frozen worker](NATIVE_WORKER.md). Use trusted executables built from the
same checkout. Close other test windows and let the fixture control its own
windows until it exits. The fixture uses disposable profiles and a loopback
model. It never asks for a provider key.

Build both desktop variants with the test driver. Keep these builds private.
Use the ordinary builds without `smoke` for distribution.

```sh
cargo build --locked --offline --release -p variant1-host --bin variant1-host
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features smoke --target-dir target/source-test
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features smoke,bundled --target-dir target/bundle-test
```

The arguments below assume Cargo’s default host target directory. Set
`WORKER` to the absolute worker executable path. Choose a new output
directory outside the worker tree. The parent directory must exist.

```sh
node scripts/test-native-rollout.js \
  --source "$PWD/target/source-test/release/variant1-desktop" \
  --bundled "$PWD/target/bundle-test/release/variant1-desktop" \
  --host "$PWD/target/release/variant1-host" --worker "$WORKER" \
  --out "$PWD/target/desktop-run"
```

In Windows PowerShell, set `$worker` to the full path of `variant1-worker.exe`
and run the same check from the checkout root.

```powershell
node scripts/test-native-rollout.js `
  --source "$PWD\target\source-test\release\variant1-desktop.exe" `
  --bundled "$PWD\target\bundle-test\release\variant1-desktop.exe" `
  --host "$PWD\target\release\variant1-host.exe" --worker "$worker" `
  --out "$PWD\target\desktop-run"
```

The runner stages a temporary application, moves it and checks the installed
files against its staging record. Each build runs setup, trial mode, persistent
Python cells, history search, detached chats, turn controls and credential
review. Each scenario relaunches once after a normal quit and once after a
forced exit in separate profiles. Credential review uses a simulated store.

Add `--settings` to either command to run 64 cases in total. The runner uses
`rustc` to build a local model simulator for the startup preference review.
It previews plugin installation and activation with an inert fixture, cancels
both, reviews a model download and declines removal of a generated model.
It restores a saved notebook checkpoint, cancels a request to close Python
and verifies that the original worker is still running. A separate fixture saves
a context view, reads it back, searches the view and expands one entry without
starting a notebook. Other checks inspect search choices, messaging permissions and the speech and
service key panels. The fixtures use simulated services and disposable profiles.
The source build also opens the empty key forms and cancels them. The moved
app keeps credential access off. The runner verifies the named screenshots
and checks the number of local chat turns and worker launches for each case.

Add `--managed-browser` to stage the pinned Playwright and Chromium files from
this checkout and run four additional cases. The package check covers the
browser files before and after relocation. On macOS the fixture exercises
browser selection and tool calls. On Linux and Windows it checks the
headless-only settings, backs out of the approval screen and verifies that
approval is still required after relaunch. This check on Linux and Windows
does not start a browser session. With `--settings` and `--managed-browser` the runner checks 68 cases.

Add `--project-files` for four more cases. The fixture opens a disposable
project in the source and relocated apps and tests both quit and forced exit.
On all three platforms it checks a successful save and verifies that a
conflicting edit leaves the external change intact. Use all three flags for
72 cases. The [Windows project checks](NATIVE_MIGRATION.md#check-windows-project-files)
also cover file identity and permissions.

Add `--compare-profiles` for two more cases. Each desktop opens the comparison
window once and checks a pair of stopped, disposable profiles. It must show one
retained turn, one extra turn and one extended branch. The fixture checks that
both profiles stayed unchanged and the regular app profile was never opened.
These two cases use a normal quit without a relaunch. All four flags together
run 74 cases.

To also check files and pending work, add `--verify-artifacts` alongside
`--compare-profiles`. Each desktop runs a second comparison and selects the
file check. The trial adds an empty file, so its file count increases while
the total bytes stay the same. Only the trial has an expired reservation for
a saved automation result. The check verifies both reports and captures the
file and work sections. All five flags together run 76 cases.

The output contains one record and a screenshot folder per successful run.
Only a complete run writes `checks.json`, after all requested cases, decoding and
hashing every screenshot, verifying the moved application again and removing
the temporary package. On a failure, keep the partial results and use a new
directory for a repeat. These checks leave platform signing, actual key
storage, live providers and device permissions for separate verification.

### Check saved desktop results

Keep the complete output directory, including `staged.json`, the individual
run records and the PNG folders. Record the SHA-256 of `checks.json` separately
on the machine that ran the test. To check a transferred copy, use a trusted
checkout of that revision with its Python environment. For example, to check
the extended Linux run, use

```sh
node scripts/verify-native-rollout.js --target linux-x86_64 --settings \
  --sha256 "$EXPECTED_SHA256" "/absolute/path/to/desktop-run"
```

To check a rollback report alongside these results, add
`--handoff "/absolute/path/to/handoff.json" --handoff-sha256 "$HANDOFF_SHA256"`
with the digest recorded on the test machine. The two reports must agree on
the platform, application version, resources, host, worker and runtime. The
production desktop must differ from the test launchers. Add
`--production-sha256 "$DESKTOP_SHA256"` with the production launcher's digest
from your build record. Use `--production-startup` with the verifier to
require all four launches in the handoff file. Add `--second-launch` to require
a matching acknowledgement and a refusal of the other mode in every run. This also checks both handoff
results, including the number of calls, cell executions and retained receipts.

If the handoff includes `previous_native`, the verifier also checks both
earlier-host results. Use `--previous-host-sha256 "$PRIOR_SHA256"` with
`--handoff` to require them and match the earlier host to your build record.
Add `--previous-tree-sha256 "$PRIOR_TREE_SHA256"` to require both
`previous_packaged` results and verify the earlier installation digest.
Use `--first-launch` with the verifier to require the two additional
default-profile checks.

The other supported target names are `windows-x86_64` and `macos-aarch64`.
Omit `--settings` to accept the base set of 28 cases. Add `--managed-browser`
to require the four browser cases and a recorded browser payload digest.
If the handoff also includes the browser, the two payload digests must match.
Use `--production-browser` with `--handoff` to require this match. Add
`--production-startup` to require actual production desktop launches too.
Use `--project-files` to require all four project checks for the recorded
platform. Each result must include the edit and conflict screenshots and
report `filesReadOnly: false`. Use `--compare-profiles` to require the two offline
comparisons, including the form and result images from each desktop.
Require the extra file checks with `--compare-profiles --verify-artifacts`.
Without `--sha256` the command
reports the digest but cannot tell whether the report and its files were
replaced together. It checks the recorded build identities, desktop fixture,
application version and worker source digest. It then checks the run order,
receipts, activity counts, expected filenames and decoded PNGs. It does not
launch any executable from the report or contact a provider.

Use a separate run from each target system. Checking a copied report does
not exercise the desktop on the computer that verifies it.

## Read earlier messages

Opening a chat returns its newest 1,000 visible messages at most. The host limits the serialized messages array to 4 MiB. If an individual message exceeds that limit, the display includes its ID, role and time with `content_omitted: true` and a short notice. The stored message stays intact. Reading a page does not send a turn or change the model context.

The top-level `history_page` on `chat:session` has schema `variant1.history-page.v1`. Its zero-based range includes `start` and excludes `end`. The count in `total` covers visible messages on that branch. When `has_before` is true, use `before` once on the same socket to fetch the preceding 100 messages at most. Send exactly `type` set to `chat:history:before`, a fresh `request_id`, the current `session_id` and `before`. A successful `chat:history:page` echoes those three fields and includes `ok`, `messages` in conversation order and the new `history_page`. At the beginning, `has_before` is false and `before` is null.

A new session read, window handoff, chat switch, changed branch head or reconnection invalidates the old cursor. On `history_stale`, reload the current session before trying again. On `history_unavailable`, the host could not read that page safely. It returns no partial rows. Reloading history does not retry a message.

To inspect a search hit, include a fresh string `request_id` of 1–512 characters with `chat:search`. Match both the query and the returned request ID. For a message result, send `chat:history:around` with its `session_id`, `node_id`, `branch_id` as `expected_branch_id`, the query and a new request ID. A title result has no message to inspect.

The `chat:history:window` response includes the matched message and up to two messages on each side. Each excerpt has up to 4,096 characters. Use `text_offset` and `text_total_chars` to identify omitted text. A mismatch returns `history_node_unavailable` with no messages. Viewing this excerpt preserves the cursor for earlier messages and sends nothing to a model.

## Existing Python host with optional Rust services

The existing server and private adapter can also load individual Rust components. Their paths must be absolute and point to trusted builds for the current platform. Each selector is independent. The native host invokes its Rust runtime directly.

| Selector | Component |
| --- | --- |
| `VARIANT1_RUST_KERNEL_SUPERVISOR` | [Worker process and REPL transport](VALIDATION.md#rust-kernel-supervisor) |
| `VARIANT1_RUST_HOST_SERVICES` | [Signed bridge framing and file scanning](VALIDATION.md#rust-host-services) |
| `VARIANT1_RUST_EXECUTION_HOSTS` | Process and terminal transport from the `variant1-execution-hosts` library |
| `VARIANT1_RUST_MODEL_STREAM` | OpenAI-compatible streaming decoder from the `variant1-host` library |

After building the workspace, the following macOS checks exercise the Python service with those components and then add the Rust listener.

```sh
(
  export VARIANT1_RUST_KERNEL_SUPERVISOR="$PWD/target/release/variant1-kernel-supervisor"
  export VARIANT1_RUST_HOST_SERVICES="$PWD/target/release/libvariant1_host_services.dylib"
  export VARIANT1_RUST_EXECUTION_HOSTS="$PWD/target/release/libvariant1_execution_hosts.dylib"
  export VARIANT1_RUST_MODEL_STREAM="$PWD/target/release/libvariant1_host.dylib"
  node scripts/test-python.js tests/test_rust_host_models.py tests/test_rust_execution_hosts.py tests/test_rust_kernel_supervisor.py tests/test_rust_host_services.py -q
  npm run build:deck
  VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
    node scripts/test-desktop-host-native.js --chats 2 --read-file --command
)
```

## Current boundaries

The Rust listener binds IPv4 loopback, publishes its own PID and desktop owner in the port record, and authenticates the WebSocket and shutdown request. Adapter traffic uses a separate private key. The adapter listens on a Unix domain socket on macOS and Linux and loopback on Windows. The host observes adapter exit and desktop loss. Quit drains turns and stops owned processes.

### Move an idle chat between windows

On a native host advertising `hello.chat_windows`, a second window can share the running host. The main socket must have opened the chat. Open a second authenticated socket with `view_role=detached_chat`, the URL-encoded `view_chat_id` and `view_handoff=1`. Check the returned role, exact ID and `view_handoff` flag. Read the session on that socket. Its `submission_origin` identifies this window for one transfer.

The main socket sends `chat:window:detach` with `session_id`, a new `request_id` and that `window_id`. Wait for the matching `chat:window:state` on both sockets. A successful `detached` response transfers admission for that chat to the second socket. Re-read the session to refresh attachment availability. The main window can still work in another chat. Either participant can request `chat:window:return` with the same session and window IDs and a fresh request ID while the chat is idle. A successful `docked` response retires the detached connection's authority.

After a lost response, request `chat:window:get` with the session ID and a fresh request ID. Keep the draft in one place until the state is confirmed. A disconnect ends the transfer. Refresh the session and check the ticket if delivery was uncertain. Never resend an uncertain submission automatically.

### Model selection and credentials

When the main window receives `local_default_guard: true` in `model:options`, use the exact nonempty `local_model` from the reviewed list as `expected_local_model` on a local `mode:set` with `scope: "default"`. Omit `model`. This operation selects the current local model for future chats and never loads a file. If another window changes the model first, the host rejects the write with `local_model_changed`. Refresh the list and let the user choose again. Older clients that omit the field continue to select whichever model is current when the host receives the request.

By default, native mode accepts qualified endpoints on explicit loopback addresses. Supported transports include OpenAI Chat, OpenAI Responses, Anthropic Messages and Gemini. The fixtures in [test_rust_host.py](../backend/tests/test_rust_host.py) and [test_native_host_providers.py](../backend/tests/test_native_host_providers.py) show the model entries and trusted-local support matrix. Built-in provider fixtures use explicit loopback overrides and `synthetic_auth: true` with a fixed test credential.

For the built-in desktop providers, the main window sends `cloud:provider:check` with the canonical `provider`, a fresh `request_id` and `check_desktop: true`. A saved LM Studio key requires separate approval. Show the fixed destination `http://127.0.0.1:1234/v1` and add `use_saved_key: true` and the current `credential_revision_by_provider.lmstudio` as `expected_revision`. A keyed listing and subsequent requests use the same HTTP/1.1 connection. A new connection needs another explicit check, even at the same address. The Python host also requires this approval for a saved key. Keep just one usable LM Studio credential in that profile.

Ollama Desktop Cloud, Hermes and keyless LM Studio requests verify the selected model on the connection carrying each prompt. This check does not establish the identity of the application that first accepted the connection. Verify the local server before approving access. A failed check stops that request.

Changing the default affects future chats and sends no prompt. Existing chats keep their pinned models. When a chat changes models, the host checks the target context limit before changing the saved route. A chat that fits sends no preparation request. A longer chat may require one billed summary request to its current model. That call has no tools or replay context. If the current route is unavailable, the summary fails, or the target still cannot fit the chat, the switch is rejected. Read the correlated `session:settings:ack` and refresh the saved route if the connection closes during preparation. Never automatically repeat the action. Run the native desktop fixture with `--catalog --manage --relaunch` to check search, favorites, recent models, the saved default and separate routes across a restart.

To change reasoning on the current model, the main window sends `reasoning:effort:set` with the chat `id`, a fresh `request_id` and a supported `effort`. Wait for the matching `session:settings:ack`. Changing effort preserves the last measured input. A model switch clears that measurement. In `chat:context`, distinguish the provider's latest input and cached token counts from the estimated next request. The breakdown across messages, tools and other input is approximate.

The authenticated main window can list custom endpoints with `cloud:custom-endpoints:list`. Use `cloud:custom-endpoint:validate` for an offline check before saving. Set `discover_models: true` on the endpoint only for an explicit network probe. The host bounds the response and rejects redirects. Discovery leaves the active credential position unchanged. Saving and activating are separate operations.

On first launch the native host creates missing model, tools and messaging configuration files. It preserves existing files and pinned routes. Model and service credential access start disabled. In the main window, open Accounts and review the two permissions independently. Saving a choice takes effect on the next launch. Disabling both keeps the key and stored credentials. Opening the panel never creates a key or contacts a provider.

The authenticated main connection can request `credentials:access:get` with a fresh `request_id`. The reply distinguishes current and saved permissions. An approved `credentials:access:set` includes `request_id`, the exact `expected_revision`, a mode of `create`, `use_existing` or `disable`, the two booleans `models` and `services`, and `approved: true`. Refresh after a save or a lost response. The encrypted selection in `private/credential-access` binds the key and profile location. Moving a profile, losing its key or damaging that selection can require a new review. Restore the original key before re-enabling access. A complete rollback of both key and profile can also restore an earlier permission choice.

For development, an explicit `VARIANT1_RUST_MODEL_CREDENTIALS` or `VARIANT1_RUST_SERVICE_CREDENTIALS` path overrides the saved selection and makes it read-only for that launch. On Unix use a private Fernet key owned by the current user with permissions `0600`, a single link and a trusted directory chain. Windows uses current-user DPAPI. Keep both variables unset for account-free tests. Each value must be an absolute path. Never put API keys in these variables.

To create a first key in a fresh profile, set the desired model or service credential selector to the absolute path `$VARIANT1_DATA_DIR/private/secretstore.key` and set `VARIANT1_RUST_PROVISION_CREDENTIALS=1` for that launch. Keep the selector for subsequent launches and remove the provisioning flag. Back up the key securely with the profile. Provisioning refuses to replace an issued key that went missing. Restore the original key to regain access. Use the authenticated main window to manage individual credentials. A change to a credential pool leaves the model choice for each chat intact.

The host reads encrypted entries in `cloud.keys` or `cloud.credential_pools`. Each model must pass the profile support rules. A built-in remote provider uses its fixed HTTPS destination. A custom HTTPS endpoint or authenticated loopback endpoint requires an exact `base_url` binding on the credential. There is no anonymous retry, redirect, proxy or plaintext key import.

For a built-in API key, request `config:get` in the main window and check `providers[].api_key_review`. A review binds the exact provider, fixed HTTPS destination, current key pool and revision to this host process. The user must confirm the change before the window sends `cloud:credential:apply` with the reviewed `base_url`, `expected_revision`, `expected_guard`, `provider`, `operation`, a fresh `request_id` and `approved: true`. Use `set` with a key to create or replace a single entry, `add` with a key to append to an existing pool, `remove` with an exact credential ID to remove one of several entries, or `clear` to remove the last key. Read the current configuration again after a refusal, disconnect or uncertain reply. Saving a key makes no provider request.

With the model credential store selected, the main window can request MiniMax device sign-in for `minimax-oauth` or `minimax-oauth-cn`. The operator chooses the region and opens the displayed HTTPS address to enter the short-lived code. The host never opens a browser. Use a fresh `request_id` for `cloud:oauth:start`. Cancel from the same window using the pending request ID. For replacement or `cloud:oauth:disconnect`, include the current `expected_revision`. The separate API-key providers keep their own accounts. Tests use synthetic grants and loopback servers. Live provider sign-in has not been tested.

At admission the host binds each turn to the selected provider, model, account and endpoint. A refresh for the same MiniMax login can renew its credentials during an admitted interactive request or an explicit listing. Opening the picker sends no refresh request. A change to the selected account while waiting for a reply blocks further output and tool execution from that response. A change to an unrelated account leaves the selected route usable. A session can retain an explicitly discovered model across restart while its stored selection and provider settings still match.

The main window also supports device sign-in for `openai-codex`. The operator opens the displayed address and enters the one-time code. The host uses its selected credential store and never imports CLI credentials. An encrypted continuation returned with a tool call stays in memory for that generation. The host leaves it out of the transcript and public summaries.

When running from source, the main window can offer personal xAI sign-in through the selected encrypted store. The owner reviews the subscription policy and opens the private link manually on the same computer. Only the requesting window can finish or cancel the pending flow. The link expires within five minutes. Disconnecting requires a separate acknowledgement if a stored paid key can take over. Packaged hosts omit this sign-in flow.

With a personal xAI subscription already saved in the selected VARIANT-1 credential store, a qualified subscription route uses the xAI Responses transport. The host checks the account and its billing policy before refreshing a due credential. The separate paid API-key route requires an enabled key and a policy that permits it. Opening the provider picker does not refresh credentials. The host does not read a CLI account.

Before sending a cloud request, the host checks the outgoing payload, including earlier messages and Python results. It replaces known credentials in text with placeholders. A suspected secret in a user message blocks the request while that message remains in context. Start a new chat without it or select a local model. For a completed Python call, the host can withhold the affected historical fields without running the cell again. These checks leave local chat history intact. Keep credentials out of chat and notebook output.

### Review a custom endpoint

From the main window request `cloud:custom-endpoint:review` with a fresh `request_id`. A `cloud:custom-endpoint:reviewed` reply identifies each destination, its model, whether a chat or policy depends on it, and the operations available there. The revision belongs to that window. This read never contacts an endpoint.

Submit one `cloud:custom-endpoint:apply` per confirmation with a fresh `request_id`, the reviewed `expected_revision`, an `action` and `approved: true`.

| Action | Other fields | Effect |
| --- | --- | --- |
| `create` | `endpoint` with `name`, `base_url`, `model`, `context_length` | Saves an OpenAI Chat Completions destination with discovery off and no key. |
| `edit` | The same object with the existing `id` and unchanged URL | Changes its name, primary model or context window. Retains the other models and discovery preference. |
| `set_key` | `id`, `base_url`, `key` | Saves or replaces a single key in the selected encrypted store. |
| `clear_key` | `id`, `base_url` | Clears that endpoint's single key. |
| `remove` | `id`, `base_url` | Retires an unused, keyless endpoint. |

Use canonical HTTPS destinations or HTTP on a literal loopback address, with no trailing slash, query, user information or fragment. The host checks saved chat assignments, defaults, recovery routes and credentials again before applying a change. Switching the default is a separate action. After `cloud:custom-endpoint:applied`, rejection or a lost response, read the current list again before making another decision.

### Short-lived helpers

In a development checkout, Electron uses the Rust host for workbench file operations and managed search cleanup when `VARIANT1_RUST_HOST` points to the executable and `VARIANT1_RUST_HOST_MODE=native`. A missing or invalid selected executable fails the operation. The default Python and adapter modes keep their Python helpers. Packaged Electron uses its bundled backend.

The native executable can run the following operations without opening the listener or starting the agent. A successful operation exits with code 0. An operation failure returns 1 and invalid arguments return 2.

- `--workbench-file rename <absolute-source> <absolute-target>` changes a name without overwriting a competing entry. An existing destination produces `destination_exists` on standard error. The desktop validates the project, file identity and user intent before submitting the paths. Unix paths can contain non-UTF-8 bytes.
- On Linux, `--workbench-file metadata <absolute-original> <absolute-stage>` copies metadata to a distinct staged regular file before the desktop publishes an edit. The Rust desktop can also use `variant1-workbench-files` directly on Linux and macOS.
- `--cleanup-searxng <absolute-profile>` runs after the owning host exits. It checks ownership and local managed settings before attempting cleanup. A missing container record requires no action.

### Local inference

Use **Settings → Workspace → Diagnostics → Run checks** to inspect the saved configuration from the main window. The settings check reads credential formats, the selected model route and recorded MCP status. The runtime check inspects local installation records and configuration. Neither check validates a key with a provider, starts a model or tests a network connection.

The main window sends `doctor:run` and `inference:doctor` with separate request IDs. The replies are `doctor:result` and `inference:doctor`, each with a summary and findings. Use an empty `runtime_id` for the selected runtime and `findings_only: true` to omit the installation targets and their file paths from the runtime report.

For an existing MLX, vLLM, SGLang or OpenAI-compatible server, open **Settings → Models → Existing server** in the main window. The host checks the saved local mode, runtime, model ID, context size and anonymous loopback address. `doctor:run`, `inference:doctor` and `inference:attachment:get` use the same eligibility checks without contacting the server. When no connection can be reviewed, a successful attachment read includes a fixed `unavailable_reason` code. Invalid values and credential names stay out of the diagnostic.

Review the exact destination and model before choosing **Connect**. The host checks the advertised models on one HTTP connection and uses that connection for this chat. After it closes, review the server again before sending. The saved route stays inactive until you reconnect or select another model.

For an already running llama.cpp server with `local.autostart` set to `false`, configure the absolute path of the selected GGUF. Both the Rust and Python hosts check the model path reported by `/props` on the HTTP connection that will receive the prompt. Use a trusted server that supports persistent HTTP/1.1 connections. A closed connection or a different model can leave a request unavailable. Verify the server and model before trying again. A matching path is a claim by the server and does not authenticate the process.

The `hello` and `config` messages report `engine_ready` for the local process. For a local route, `model_ready` also requires that the ready engine matches the selected model and has finished switching. An ejected model stays selected and reports `model_ready: false`. Reading these fields does not start the engine. A configured cloud route can be ready while the local engine is off.

Read `local-models:get` to inspect the installed files and selected runtime. On a host with `guarded_controls`, include the chosen row's `id` as `model_id` and its `file_identity` as `expected_file_identity` in `local-models:activate`. Include `runtime.model` as `expected_current_model` and `runtime.instance_id` as `expected_instance`. Use an empty string for a missing process. To stop a running managed model, send `local-models:eject` with its nonempty `expected_instance`. If the file or process changed, inspect the library again before making a new choice.

For a split GGUF, select the first part. The host checks all numbered parts and the declared projector at selection, before launch and on reuse. An incomplete set, a linked component or an unexpected file replacement invalidates the selection. Re-select a manually managed model after replacing a part. New managed downloads include a file identity record. A copy that changes file identities may need to be imported again.

The native host records the files allocated to each unfinished download. Recovery removes matching temporary parts and preserves unrelated files. An interrupted removal restores the model if the host has no committed removal record. Otherwise the host finishes removing only matching files. Unexpected files or a conflicting receipt result in a warning under `local-models:get`. Keep the affected directory and its record together while investigating the warning.

The native desktop uses `hub_review` from an explicit main-window `local-models:get`. Request `local-models:review` for each search, file list, download or cancellation. Review the exact action and, for downloads, every file in the manifest. Confirm or decline with `local-models:confirm`, a fresh request ID, the review ID, the unchanged action and a Boolean `approved`. Reviews are single-use and expire after two minutes. Use the same connection throughout. A new inventory invalidates previous reviews. Anonymous access is the default. A saved key requires a separate choice for each request. Listing a repository pins a commit for the reviewed download. Downloading a model does not activate it.

The main window can use `local-models:search`, `files`, `download`, `cancel` and `delete` with a request ID. Discovery contacts Hugging Face only on request. A configured Models credential is sent to the catalog origin only. The host resolves a branch to a commit, checks all GGUF parts and the optional projector, then stages the files under the profile. It verifies size, header and any supplied SHA-256 before publishing a complete directory without overwriting an existing one.

Use `local-models:get` to recover a transfer after reconnecting. Reusing the same request ID and selection returns the retained job. Changed selections require a new ID. After restart a verified complete publication counts as done and unfinished work stays interrupted. Eject a running model before deletion. Only an owned download with a matching manifest and no unexpected files can be removed through this interface.

`hardware:telemetry` samples CPU and memory on demand. It includes the Rust host, live Python workers and the managed local model process. It omits unrelated applications. CPU use requires two samples. The operations view keeps up to 180 samples in memory.

On Linux and Windows, an authenticated telemetry request or a request to `/gpus` can also collect NVIDIA device memory, utilization, temperature and power readings. The host looks for `nvidia-smi` in trusted system locations only when asked. Queries share a 1.5-second deadline and the host can reuse a sample for 750 ms. Unsupported metrics stay empty. A restricted `CUDA_VISIBLE_DEVICES` or `NVIDIA_VISIBLE_DEVICES` setting suppresses the probe. Per-process figures include only the app’s own processes.

The native host scans the profile’s `models/user` folder. Use a managed installation or set `local.binary` in `config/llm_config.json` to a trusted llama-server executable. Qualify the model in `action_surface.support_matrix`. Changing a session to another installed model can start the server. The host verifies its model identity before accepting a reply, preserves other chats’ pinned routes and rolls back a failed switch. Eject stops a managed server and its children. An externally managed server with `autostart` disabled must report the configured model path on loopback. Its lifetime stays with its operator.

`model:options`, `capabilities:get` and the local inventory are passive. A main window can request a managed llama.cpp installation when `inference:platform` reports `local_runtime.native_install` and the target is manageable. Send `inference:install` with a fresh `request_id`, `runtime_id` set to `llamacpp`, `target_id` set to `managed-binary:llamacpp`, and `operation` set to `install`, `update` or `repair`. Choose `auto` or a listed backend. The request can download the pinned release from GitHub and restart the active managed server. It does not download model weights. The installer checks the pinned size and SHA-256, validates unpacked files and probes the reported build before activation. A repair preserves an altered installation and can obtain a separate verified cache entry.

If an installer lost its lease after starting, either host can report `outcome_unconfirmed: true`. Inspect the installed build and the saved runtime settings before deciding whether to start another installation. Neither host automatically repeats that interrupted operation. A lease that expired before the installer started can return to the queue.

Read `inference:install:jobs` to recover progress after reconnecting. Cancel with `inference:install:cancel`, a fresh `request_id` and the exact job `id`. Python and Rust show each other’s pending jobs and allow cancellation. Each host runs only its own job kind. If the runtime or saved settings change before activation, refresh the inventory before starting a new request. A failed settings write causes the host to try to restore the previous running model. The release tests use synthetic archives and a simulated local server. Live downloads, hardware acceleration and real inference still need validation.

Use `inference:operations` in the main window to inspect saved runtime, install and benchmark records. A missing measurement stays unavailable. Reading these records does not launch an engine, run a benchmark or contact a provider.

The main window can save or remove inference recipes and nodes, and import a recipe from an existing node. Send a unique `request_id` and include the last `updated_at` as `expected_updated_at` when editing a record. A node cannot be removed while a recipe names it. Automatic recipe launch remains unavailable here. Disable an existing automatic launch before changing its target. A Python host can still run a saved automatic launch on startup.

For a saved `llamacpp` recipe, send `inference:recipe:launch` with its `id` and a fresh `request_id`. The host uses the managed llama-server and an installed GGUF model. Launch settings come from the local engine configuration. A saved recipe’s extra arguments and environment stay private and are ignored by this launcher. Launches for remote nodes and other runtime types are unavailable here.

The initial `inference:runtime:process` reply identifies the job. Read `inference:recipes` for its current state. Repeating an identical launch request returns its original job. Use `inference:recipe:cancel` with that `job_id` to cancel pending work. A queued launch belongs to the host that created it. A pending launch on either host prevents a second launch.

On a regular main window, `queued_python_launch` can identify a remote or
unsupported recipe queued by Python that has never started. To cancel only
that request, send `inference:recipe:cancel-queued` with its `job_id`,
`recipe_id` as `id`, `proof` as `expected_proof` and a new `request_id`.
The proof lasts up to five minutes on the same connection. Verify the
matching `inference:recipe:cancelled` reply, including `checked_proof`.
Refresh if the result is uncertain. Saved automatic launch preferences
still apply when you reopen the previous app.

Each recipe exposes `crash_loop` with `failures`, `blocked` and `window_s`. Three failed launches or unexpected exits within five minutes temporarily block a new launch or restart of that recipe. A repeated request with its original ID can still retrieve its existing job. Deliberate stops and cancellations do not contribute to this count. The counters live in the host process. Refresh the list to check whether an older failure has expired. A managed llama.cpp recipe requires an explicit launch after a crash.

Use `inference:runtime:restart` or `inference:runtime:evict` with the active recipe `id` and its `process.instance_id` as `expected_instance` to replace or stop its server. Each restart targets the process selected at admission. A direct model switch revokes the previous recipe’s control over the process. If a switch fails or is cancelled, the engine attempts to restore the prior model and its recipe controls after checking file identities.

Send `inference:benchmark:start` from the main window with a fresh `request_id` and optionally a model, endpoint, prompt and round count. Omitting the endpoint uses the selected local model. Explicit endpoints receive the prompt through their OpenAI-compatible chat API with no credentials or redirects. The default is three rounds, with a maximum of ten and a prompt limit of 2,000 characters. Use `inference:benchmark:cancel` with the job's `id` and a new request ID to stop. Read `inference:benchmarks` for progress and completed results.

The host retains up to 250 benchmark reports locally and returns the latest 100. Each report identifies the endpoint and model and includes timing, throughput, token counts and a memory sample. When the endpoint omits usage, counts approximate output using nonempty streamed content fragments. Benchmark history excludes the prompt and generated output. Interrupted runs do not resume.

Only `inference:node:probe` requests node diagnostics. It reads the registered model list, checks that the node and its credential are still current, then queries the management endpoints. Redirects are disabled. A service credential is bound to the configured base URL and is omitted for a separate management URL. Legacy environment-variable credentials require explicit reconfiguration. Results stay in memory and a changed registration invalidates the report.

Send `inference:telemetry` from the main window for local model activity. The first read also subscribes that connection to changes, grouped into 200 ms intervals. The latest active request takes precedence over the last finished request. The five-minute window summarizes up to 512 completed, failed or cancelled requests. Live counters reset on restart. Opening the monitor leaves the model stopped if it was idle.

`inference:operations` includes the same live snapshot and up to 40 recent requests. Local chat, context summaries and HTTP requests share a history of up to 2,000 entries under `data/inference`. Entries contain a generated request ID, model file name, source, status, timings and counts. They omit chat IDs, full model paths, endpoints, prompts and generated text. When the server omits token counts, the display uses streamed chunks as an estimate.

The local HTTP routes require the host bearer token. Read `/status`, `/v1/status`, `/recipes` or `/runtime/targets` for passive inspection. Fetching `/v1/models` can start the selected model. Send a JSON object of at most 64 MiB to `/v1/chat/completions`, `/v1/tokenize` or `/tokenize`. Chat accepts the selected file name, `default`, `variant1-local` or an omitted model. Each request leases the same local engine used by chat. A streamed reply holds the lease until completion or disconnect. The host sends its own request to the verified local endpoint, strips caller credentials and cookies, and disables redirects and retries. Request history records timing and counts without prompts or replies. Live GPU sampling remains unavailable.

`POST /launch/{recipe_id}` queues a saved local recipe through the same job service as the main window. Include a unique `request_id` and the recipe’s `expected_updated_at` to bind the request to the reviewed version. An identical request ID for the same launch returns the prior job. Check `/recipes` for progress. `POST /evict` waits for the current stream and refuses to stop a replacement process. Include the recipe `id` and `expected_instance` for a specific recipe, or just `expected_instance` for a direct selection. Both routes accept an empty body for older callers or a JSON object of up to 4 KiB. A bodyless launch gets a new request ID every time. Check status after a lost reply before sending another request.

`doctor:run` reports local configuration issues without contacting providers. The main window can change `local:prewarm:set`. Automatic warmup requires a saved preference, managed startup explicitly enabled and a verified local model and executable. It leaves an externally managed listener alone. Eject stops a pending launch and preserves the preference.

The main window can inspect or change `provider-recovery:get` and `provider-recovery:set` settings. Each turn uses its initial policy. After a definitive first-request failure, `provider-recovery:offer` can suggest other eligible routes. Changing models and submitting again require user action. A cooldown expires without sending a request. A partial stream, ambiguous transport failure or response after tool execution never causes automatic resubmission.

When an HTTP 200 stream carries a provider failure, usage limits retain `status_code: 200` and add `stream_error: true`. A recognized error also sets `stream_status_code`. Numeric retry hints from the stream round up to whole seconds and stop at four hours. A failed or truncated response keeps any reported usage in the request ledger. Check `route.disposition` for the completion reason. A truncated or invalid tool batch executes no calls.

An interactive cloud turn can show explicitly public provider summaries when both the selected route and the outgoing request allow them. On `thinking` frames, replace the previous text for the same run and `summary_id` only when `summary_revision` increases. Drop cancelled or discarded summaries. Completed summaries are display metadata in `provider_summaries`, excluded from tool counts, model history and usage records. Private reasoning and replay data stay out of these frames.

### Local performance

In a main window with `performance_summary`, request `performance:summary`
with only a fresh `request_id` and the current `session_id` alongside the type.
Display the matching successful result in that chat. Refresh manually to
take another sample. The CPU percentage measures the whole system over a
short interval. Available and total memory are in bytes. An unavailable
measurement is null.

Local counters cover this host's llama.cpp traffic across chats. Active
requests are counted separately. The last five minutes include up to 512
requests that completed, failed or were cancelled since this launch.
Output tokens count successful requests. Average time to first token and
decoding speed use only successful requests with a positive measurement.
Reading the summary starts no model, provider request, GPU helper or
subscription. It returns no process, chat, request or model identifiers
inside the result.

### Model usage

A main window with `usage_summary` can request `model:usage:summary` for the
current `session_id`. Include a fresh `request_id` and set `days` to 1, 7 or
30. Display the matching reply only on that connection and in the same chat.
The profile totals cover the inclusive UTC dates shown. They count recorded
local and cloud attempts, including failures and cancellations. A partial cost
excludes unpriced requests. An unavailable cost has no amount. A missing
ledger or unconfirmed aggregate update deserves review before relying on
these numbers. A failed read leaves the totals unknown.

Both hosts keep request metadata in `data/model-usage.sqlite3` and aggregate
counts in `config/cloud_usage.json`. Keep these files private to the profile.
Neither host follows linked accounting files. If the Python host encounters
an unsupported aggregate or a newer write after it opened the profile, it
keeps the on-disk totals intact. Its in-memory counts may then differ from
the saved totals. Stop both hosts and preserve the profile before investigating.

Recent attempts show the current chat's entries among the last 32 requests
held in memory across the host. This list starts empty on restart and is
independent of the date range. The summary omits account names, prompts,
outputs, model identifiers and image content.

The main window can request `model:usage` and `cloud:usage`. For a single request, use `model:request_manifests` with the exact `manifest_id` and owning `session_id`. Without a filter, the host returns the most recent 32 entries in memory. A detached chat sees only its own entries. The manifest records request metadata, timings and reported token counts. It excludes prompt text, images, tool values, endpoint URLs and headers. A failed usage write never causes a second provider call.

### Opt-in services

Leave the following selections unset when running the offline suite.

- `VARIANT1_RUST_SERVICE_CREDENTIALS` selects an absolute private key file for speech, web search and messaging. Model access has its own selector. A new speech key is bound to its configured endpoint. A changed destination or stale key invalidates the request. An out-of-process credential change can require a restart to refresh the status display.
- Automatic speech requires `auto_tts` to be enabled at submission and still enabled when the interactive reply settles. Only the initiating live window can receive the audio. Changing chats, stopping, disconnecting or starting a new turn revokes pending output. Reconnection, child runs, queued resumes and automatic goal continuations do not trigger playback.
- The main window can change the search provider with `web_search:set`. Use `web_search:credential:set` and `web_search:credential:clear` for dedicated search keys. Include a fresh `request_id` with each change. Changing the provider or clearing its key cancels searches using the old settings. A bare `searxng:status` returns cached information. A regular main window can request a fresh check. Trial profiles cannot probe, start or stop a search service. Automatic startup also requires an enabled SearXNG provider with a managed loopback endpoint and autostart enabled. The manager leaves external instances running.
- On a main connection that advertises `web_search_choices`, send `web_search:choices:get` to review each provider's destination and whether it uses a saved key. This read never makes a search or probes an endpoint. Send `web_search:choices:select` with a fresh request ID, the review ID, the selected provider and `confirmed: true`. The review expires after two minutes and any attempt consumes it. Changing settings, refreshing the list or leaving the chat invalidates the review. A change applies across chats and cancels active searches. It does not start a managed server.
- On native restart, a reviewed selection must still match the provider, network origin and managed startup settings. If they changed, search stays off until you review a provider. Saving a key leaves an anonymous selection anonymous. Removing a required key blocks the search. To change the access mode, disable search and review the provider again.
- After a switch back to Python, disabled search stays off. A reviewed anonymous provider ignores inherited API keys. A reviewed saved-key choice requires a dedicated web credential at its configured destination. If the credential is missing or the destination changed, check the saved account and select the provider again. An explicit provider selection in Python restores its usual credential lookup rules. Search API requests with credentials do not follow redirects.
- For service accounts use `service-settings:get`, `service-settings:set` and `service-settings:clear`. A network check requires a separate `cloud:provider:check` request. An unchecked provider has no verified result. Test with a disposable profile and a loopback endpoint.
- If `hello.service_key_review` is true, the main window can request `service-keys:get` with a fresh `request_id` and the viewed `session_id`. The reply lists editable dedicated keys for web search, model downloads and cloud browsers. Each row names its destination. Stored status describes the local record. The read never calls a provider.
- Show the exact service, provider and destination before requesting confirmation. To save or clear one profile-wide key, send `service-keys:set` or `service-keys:clear` with those three fields, the same session, a new request ID, the returned `review_id` and `confirmed:true`. Only a set includes `key`. The review expires after two minutes and is consumed by the first decision. Read again after a change or refusal. A reviewed anonymous search stays anonymous. Model downloads require their own choice of access on each request.
- To change a cloud browser key, switch any chat using that provider back to its embedded browser and confirm the remote session closed. Both settings interfaces protect keys for outstanding sessions. If a receipt is unreadable, check the provider's session inventory before recovering the original profile. Keep the original key available for cleanup.
- The source host can start messaging with `VARIANT1_RUST_MESSAGING=1` and an enabled, authorized Telegram or Discord adapter in the profile. For an individual connection in the packaged desktop, use the [per-launch review](#review-one-messaging-connection). This can contact the provider and deliver replies. The native transport uses a separate conversation per route. Telegram and Discord accept text and attachments. Messaging plugins accept text only. It never supplies the model with Python or desktop tools. Inbound ticket recovery consults committed replies without sending a second model request.
- On the native WebSocket, request `messaging:get` on a main window. Use a fresh lowercase hyphenated UUID as `client_request_id` for each read and decision. An explicit read returns `messaging:gateway` with a single-use `pairing_guard` valid for up to two minutes on that socket. Review the platform, sender, conversation and access rules. Send `messaging:pairing:approve` or `messaging:pairing:deny` with that platform, the exact string `user_id`, pending `request_id`, `expected_pairing_guard`, `confirmed: true` and a new `client_request_id`. Use `messaging:pairing:revoke` without the pending ID for an approved sender. Only the caller receives the correlation ID. After a change, rejection or lost response, refresh and review again. Revocation leaves other allow rules intact. Approval does not replay a previous message.
- The built-in adapters check sender, conversation, prefix and mention policy before requesting media and check access again before delivery. Each message accepts up to eight files, each at most 40 MiB. Telegram downloads use the bot file service and Discord uses its HTTPS CDN for the original channel and attachment. Neither follows redirects.
- Incoming files stay under the profile’s `data/attachments/messaging` directory. The host verifies the file size and SHA-256 digest before each use. The selected model can receive images within the chat image budget and UTF-8 text up to 12 KiB per file. Other files receive a short notice. Later turns retain the caption and attachment labels without replaying file bytes. Treat the files and their contents as untrusted. These checks use local simulators and disposable profiles.
- An installed messaging plugin requires the same messaging and credential switches plus an enabled adapter and a grant in `VARIANT1_RUST_MESSAGING_PLUGINS`. Supply a JSON array of up to 16 objects, each specifying `adapter`, `package_id`, `package_digest` and `contribution_id`. A plugin runs installed code. Review the package and the account before granting access. A package update needs a new matching grant.
- A coding check requires a matching visible review and a recipe already registered by the host. No recipes are registered by default. A cancelled or unconfirmed recipe stops the batch.
- `desktop:status` checks availability without starting a driver. The native permission action requires the main window, a request ID and an explicit `user_initiated` confirmation. Status checks and tests do not request OS permissions.

### Review one messaging connection

A regular main window advertising `messaging_live` can review one built-in
Telegram or Discord adapter for the current launch. Trials, detached windows
and hosts already using the startup switch cannot start a connection this way.
Messaging plugins still require their separate source configuration.

- Request `messaging:live:review` with a new `client_request_id`, the `adapter`
  and an empty `bot_id`. If this is the first use and the result asks for an
  ID, check the public numeric bot ID and request another review with it.
  A previously used account with missing identity records stays offline.
- Check the bot, permissions and pending deliveries in the review. Start
  can contact the service, receive messages and attachments, run the model
  and send replies. It can resume eligible work from an earlier launch.
  An uncertain send remains on hold.
- For `messaging:live:decide`, copy the reviewed `adapter`, `bot_id`, `action`,
  `connection_id` and `review_id`. Send a fresh `client_request_id` and a
  boolean `approved` on the same connection within two minutes. The review
  works once. A changed policy, credential or pending delivery can require
  another review. The service checks the bot identity before starting work.
- A `starting` result means the connection attempt has begun. Review again
  to see its state or to stop that exact connection. Stopping cannot retract
  delivered messages or requests already in flight. Returning to Python
  leaves replies owned by the native host for native recovery.

### Check activity before closing

When `hello.exit_activity` is true, the main window can send
`desktop:exit:activity` with only a fresh lowercase, hyphenated UUIDv4
as `request_id`. The matching `desktop:exit:activity:result` covers the whole
host, including detached chats. It counts active chats, queued or parked
inputs, active background jobs including model downloads, terminals,
processes, busy and idle Python workers and active messaging connections.

The counts can overlap. An idle worker can still hold in-memory variables.
A missing or late reply, `ok: false`, or a malformed count leaves activity
unknown. The read uses the existing input queue and in-memory records.
It does not reserve the host, interrupt a task or stop new work. Check local
drafts and unsaved edits separately before closing.

An authenticated `POST /shutdown` closes admission for scheduled work.
If a Python worker may still need to stop, the native host adds
`X-Variant1-Kernel-Drain: pending` to its `202` response. The desktop then
allows its host up to 90 seconds to exit, including time for any configured
checkpoint. It stops waiting as soon as the process exits. The usual limit
is nine seconds. The header can also appear when the worker count is
unavailable. It says nothing about whether a checkpoint was requested or
saved. Check the chat's Python settings and the last checkpoint result
after restarting.

### Review a local search service

On a regular main connection advertising `searxng_review`, request
`searxng:status` with a fresh `request_id` and `passive: true` to see the
saved address and controls. A request ID alone on an older client can probe
the local service. Only ask for a live check after operator approval.

1. Send `searxng:status` with `review` set to `check`, `start` or `stop`, the
   exact `expected_base_url` and a new request ID. Inspect the returned action
   and destination. A review lasts up to two minutes.
2. Use the matching `searxng:status`, `searxng:start` or `searxng:stop` with
   that address, the returned `review_id`, a different request ID and an
   explicit `approved` boolean. Declining discards the review.
3. Match the status receipt to the original connection, action and request.
   Another service request or a change of chat invalidates a pending review.
   If the result is unclear, inspect the service again before deciding what to do.

### Reviewing speech and dictation

The [private worker build](../backend/variant1_worker.spec) includes Edge TTS, which uses a network service. It excludes the Python modules for Piper, KittenTTS, NeuTTS and offline Kokoro. Copying voice models into a packaged installation will not enable those engines. A separately configured Kokoro HTTP service and a user-supplied whisper.cpp executable have their own setup requirements. A configured endpoint can still be unreachable.

The main window reads `speech:settings:get` with a fresh `request_id` and the viewed `session_id`. A successful `speech:settings` response contains `voice.tts`, `voice.stt` and a single-use `revision` for that window and chat. Showing the providers makes no network requests. Review the destination before sending any text or audio. A local server can forward requests to another service.

For a confirmed profile change send `speech:settings:set` with the same `session_id`, a fresh `request_id`, `expected_revision`, `approved: true`, `key` and `value`. Use one of `tts_provider`, `stt_provider`, `voice`, `speed` or `auto_tts`. The speed range is 0.25 to 4. Choose available providers and a listed voice. Wait for the matching `speech:settings:saved` response and read the settings again. Turning off automatic playback is possible even when the selected service is unavailable.

Manual playback of a saved assistant message requires both `speech_reply: true` and `speech_sample: true` on a regular native main connection. Send `speech:reply:review` with the loaded `session_id`, the visible assistant `node_id`, `text_sha256` of the exact UTF-8 message text before trimming, and a fresh lowercase UUID v4 `request_id`. The host checks branch membership, the displayed text and the 12,000-character limit. A matching `speech:reply:reviewed` with `ok: true` and status `review` supplies `voice` and a one-use `revision`. Review the text with outer whitespace removed and the exact voice selection, destination and credential use. The read sends no reply text to a provider.

After explicit approval, send `speech:reply` with the same session, node and digest, a different fresh `request_id`, `approved: true`, `expected_revision` and `choice`. Copy only `provider`, `voice`, `speed`, `destination` and `credential` from the checked `voice.sample` into `choice`. The host reads the saved text again and checks the window, voice and credentials before synthesis. The revision expires after five minutes and cannot authorize a settings change or a fixed voice sample.

Match `speech:reply:result` against the session, node, digest, revision and approval request. Only `ok: true` with status `ready` can carry playable `audio` and `mime_type`. The reply limit is 11 MiB before base64 encoding. When valid audio exceeds this limit, the host returns `ok: false` with status `too_large` and no audio. A size limit reached earlier at the provider or engine can result in `unavailable`. A provider may have already processed and billed that request. To stop while waiting, send `speech:reply:cancel` with the same five identifiers. Discard late results on stop, transfer, chat change or loss of the connection. A missing result or status `unavailable` can follow a provider request. Never resend it automatically or fall back to `tts:preview`.

For a confirmed recording use `voice:transcribe` with `request_id`, `session_id`, `expected_revision`, `approved: true`, `audio` and optional `language`. Send a base64 WAV with a 44-byte header, mono 16-bit PCM at 16 kHz and a maximum decoded size of 8 MiB. To cancel, send `voice:transcribe:cancel` with the same request and session IDs. Accept only a matching `transcript` response. Cancellation cannot recall audio already sent to a service.

The revision expires after five minutes. A new read, a settings or credential change, leaving the chat, transferring it to another window or disconnecting can invalidate it earlier. On refusal or an uncertain result, refresh the status and require a new decision. Never resend a recording automatically.

The same read includes `voice.credentials` with schema `variant1.speech-credentials.v1`. When `access` is false, review service credential access and restart after enabling it. Each editable item names the capability (`tts` or `stt`), provider and its standard HTTPS destination. Custom endpoints, including loopback overrides, and ambiguous credential sets are omitted. The `stored` flag refers to a dedicated key. When `shared_provider` is present and nonempty, removing a dedicated key may restore access through the model account. Automatic narration may start using the selected output provider on the next reply.

After explicit confirmation send `speech:credential:save` with a fresh `request_id`, the same `session_id`, `expected_revision`, `approved: true`, the exact `capability`, `provider` and `destination`, and `operation` set to `set` or `clear`. Include `key` only for `set` (1–8,192 printable ASCII bytes, no spaces). A successful `speech:credential:saved` echoes the request and session IDs and the operation, capability, provider and destination. It never echoes a secret. A save changes the dedicated key for that capability across the profile. It preserves the voice selection and model account and makes no provider request. Read settings again to see current availability.

If a profile returns to Python, a dedicated speech key still belongs to its
provider and address. A key saved without an address is limited to the
provider's standard destination. A malformed, disabled or conflicting pool
can make a provider unavailable. Review the account and its address before
replacing the key. Speech requests stop on redirects.

### Reviewing a desktop action

On supported macOS installations, the main window registers with `desktop:review:register` to receive requests. Permission to use the operating system driver and consent to an individual action are separate. Even listing the windows requires a fresh decision. The operator should check the app, window, target, literal input, and whether the action will send a screenshot or text to the model. Decline any request that might expose private information.

The host sends `desktop:review:request` only to the registered main window viewing the initiating chat. The preview identifies the operation and the exact turn, kernel generation and workspace revision. Its digest is SHA-256 of the compact UTF-8 JSON with recursively sorted keys and the `preview_digest` field omitted. Private driver tokens stay in the host. A response must match the chat, run, admission, request, approval and digest and include an explicit boolean decision. A file review cannot authorize a desktop action.

Approval covers one action. A decline, a two-minute timeout, leaving the chat, losing the connection or stopping the turn invalidates a pending request. A missing receipt after dispatch can mean the action already happened. Check the target before considering a new command. View handles expire when the turn ends.

The socket tests disable the driver. Synthetic driver tests cover positive dispatch and lost replies without screen or keyboard access. Real-device behavior remains unverified.

### Direct MCP controls

A trial can inspect saved server entries and preview a specification. It blocks
connection changes, probes and calls, including connector operations requested
by notebook code. A saved entry alone never authorizes a connection in a trial.

Only the authenticated main window can issue these requests. Include the viewed `chat_id` and `request_id`. Inspect the exact command, destination and inputs before approving a server or a call. A stdio server runs local code.

1. Send `mcp-v2:server` with `action=preview`, a server ID and the proposed spec. Omit the spec to check a saved registration. Pass the returned `spec_digest` as `approved_spec_digest` on connect or reconnect.
2. Read `mcp-v2:catalog` for a current lease. Preview an `mcp-v2:invoke` request with `preview=true`. This returns a digest without invoking the tool.
3. After approval, send the identical request with `approved_invoke_digest` set to the returned `invoke_digest` and omit `preview`. The digest binds the chat, workspace, lease, operation, arguments and request identifiers. A changed request needs a new preview. Reuse a receipt to check a lost reply. Never submit a fresh ID to retry an uncertain effect.

For a direct server with `credential_refs`, include only the reference names and destinations in the preview. After checking the spec, use `action=connect` with that same spec, its approved digest and a separate `credential_values` object mapping each referenced name to its value. A credentialed stdio connection requires an absolute executable path. The host holds those values in memory for that chat, endpoint, exact field and connection generation. It passes them only to the approved server. That server must be trusted to handle them. Use a new explicit connect to change a value or reauthorize after a disconnect. The saved server record contains references only. The host never substitutes a model account.

A project change disconnects the chat’s servers. No direct server reconnects automatically. Plugin credentials and references without an authorized grant remain unavailable.

### Deleting a chat

The native desktop can request a deletion review from the regular main window for the current idle chat. A trial or detached window cannot approve it. The review names the chat and counts every affected branch, including any hidden by the current filter. Deleting a conversation’s default branch removes all its live branches. Deleting another branch leaves its siblings intact. Check for drafts, edits, other windows, parked input and pending replies before deleting. If another main window or an affected detached window is open, close it first.

When the greeting advertises `session_delete_review`, send `chat:delete:review` with the exact `id` and a fresh lowercase UUID v4 `request_id`. The `chat:delete:result` reply includes the scope, title, affected IDs and a single-use `review_id` valid for 30 seconds. Back sends nothing. To confirm on the same connection, send `chat:delete:confirm` with the same `id`, the `review_id`, a new `request_id` and `approved` set to true. The host checks the window, branch set, conversation and session versions, transcript heads, idle turns and input queues again at commit. If the review expires or anything has changed, refresh and review again.

A successful confirmation returns the affected IDs and `next_id`, then the updated chat list and the selected session. If the result is missing or unconfirmed, refresh the list before taking further action. Never resend a confirmation automatically. A successful response with `cleanup_pending` set to true means deletion committed and the host is still retiring resources. The host retries unfinished cleanup in the background and at startup. Project files, worktrees and saved desktop browser tab addresses stay on disk.

The older Electron action `chat:session:delete` accepts the unmarked `id` and `request_id` form. It stops active work and records deletion before retiring kernels, scoped tools, connected servers and child jobs. Both hosts refuse review fields on that action. The [review tests](../backend/tests/test_rust_host_deletion_review.py) and [compatibility tests](../backend/tests/test_rust_host_deletion.py) use disposable profiles.

### Mentioning a peer or browser tab

When `chat:session` advertises `draft_mentions`, the regular main window can send up to eight entries in `chat.references` for the current idle chat. Each entry needs that chat’s `owner_chat_id`. These entries can accompany inline attachments. Queued input, commands, legacy tab references and file paths cannot be mixed with them.

- A `peer_mention` carries the selected `peer_id` and `display_name` from the peer directory. Collapse whitespace in the name to single spaces. The host checks both fields again and appends the name and ID to the prompt as plain text. The model and transcript receive that text. Choosing a peer sends no message to it.
- An `embedded_tab` carries the exact `tab_id`, `document_epoch`, `title` and `url`. Only a loaded document in the same desktop’s built-in browser is eligible. The URL must be HTTP or HTTPS, with at most 2,000 characters and 8,192 bytes. A login in the URL, a fragment or a recognized sensitive query name disqualifies it. Check the entire title and address before sending. Both go to the model and can remain in history. Checking the reference reads the tab list. It does not open or read the page.
- A missing or changed reference prevents the turn from being sent. Refresh the directory or tabs and choose again. Python rejects these two native reference kinds so a mismatched request cannot silently send the rest of the draft. Older Electron browser mentions keep their existing behavior, including an unavailable notice when a tab has changed.

### Reviewing file changes

Only the connected main window that started the turn can review an `apply_patch` request. The window registers with `patch:review:register` on each new connection. A `patch:review:request` includes the complete proposed changes, absolute paths and a digest. The host rejects previews larger than 512 KiB or containing more than 50 paths. The window has two minutes to return a single decision for that request, turn and digest.

Switching chats, disconnecting, stopping the turn or declining cancels the review. Before applying an approved edit, the host checks the project and kernel generation again and the runtime verifies the original file and parent directory. A `patch:review:ack` acknowledges a decision. Check the tool receipt to confirm whether the files changed. Review text stays out of the transcript and the provider request. This control applies to the patch tool. It does not sandbox the local Python interpreter or commands.

### Native services

- On a main window with `chat:session.inline_attachments` set to true, an idle chat can receive up to eight named snapshots in `chat.attachments`. Set `inline_only` to true on every entry. Text entries use `kind` set to `text`, `name` and `text`. Images use `kind` set to `image`, `name`, `mime` and standard base64 `data` for PNG or JPEG. The limit is four images, eight million base64 bytes per image, 100,000 characters of combined text including attachment labels, and 16 MiB for the whole WebSocket message.
- The host rejects the entire inline batch before generation if a name is duplicated, a file path is supplied, an image fails validation or the input exceeds a limit. It forwards the prepared contents to the selected model for that turn. The native transcript keeps the message and labels. Inline mode skips file staging. The model can quote file contents in its reply, and the provider’s own retention rules apply.
- Legacy clients can still send file paths or staged documents. Large text sent through that interface can leave a staged file in the profile. Browser references are checked against the current tab, owning chat, URL and title.
- Use `browser.screenshot(tab_id=...)` or `page.screenshot()` to capture one owned browser viewport. A successful capture places a PNG in the chat’s artifact store and attaches the last capture in the cell to its linked tool response. The tool receipt and saved history omit the image bytes. A changed document or owner invalidates the capture.
- A completed chat reply and its receipt commit together. The host can rebuild model input from the transcript when a checkpoint is missing or incomplete. It verifies the original sender and branch for recorded peer turns, including inherited turns. A prompt that quotes a peer envelope remains ordinary user text.
- A pending question belongs to its original chat. A detached view of that chat can answer or skip it. Cancelling the turn closes the question. Reopening the profile retires abandoned questions.
- Browser commands require a registered main window. Embedded tabs use the window’s browser. For other selections the Rust host owns a private Playwright driver. `browser.tabs()` reports this chat’s page handles. Use `page.observe()` for a fresh read. A reconnect or selection change invalidates old handles. Check the inventory after a lost reply before deciding whether to repeat an action.
- `browser:state:get` queries this chat’s inventory without creating or showing tabs. A confirmed blank tab is ready. An empty inventory is idle. `browser:settings:get` lists available options and `browser:recordings:get` lists the viewed chat’s saved recordings. The main window may save an external choice for the active chat with `browser:selection:set`, `scope: "chat"`, `confirmed: true` and the current `expected_revision`. The desktop offers a headless managed browser with recording off. The choice persists. Its approval expires on a project change or host restart.
- For a desktop without embedded tabs, check `hello.managed_browser_only` and register the main connection with `browser:host:register-managed`, schema `variant1.managed-only.v1` and a fresh lowercase UUID in `request_id`. The acknowledgement must report `embedded: false`. This connection receives no embedded tab commands. Only offer the managed option when the settings catalog lists it. A saved choice requires fresh approval after disconnect.
- Managed-only selection requires the current idle chat, its exact revision and a separate confirmation. Use `mode: "managed"` with `headed: false` and `record_sessions: false`. When `hello.managed_browser_revoke` is true, use `browser:selection:revoke` with the same fields as selection, the current approved revision and a fresh request ID. A successful `browser:selection:revoked` response closes this chat’s managed session and leaves its saved choice intact. Refresh after an uncertain result.
- On a managed-only connection with `hello.managed_browser_preview`, an explicit `browser:managed:tabs:get` request may list the approved chat’s tabs. Include the exact current `revision` and `schema: "variant1.managed-preview.v1"` with all three requests. Check both on each successful reply. Use `browser:managed:capture` only on the chosen tab, with its proof, origin, document epoch and tab ID. Review the returned PNG before `browser:managed:confirm`. Confirmation requires the new proof and the digest of the reviewed bytes. Each step expires after 30 seconds. A window transfer or an approval change invalidates the review. Confirmation permits a draft attachment. It sends no prompt and performs no model call.
- Keep the browser preferences database and its SQLite sidecars private to the profile. If a link is detected, stop both applications and inspect the profile copy before making another selection.
- The host also accepts loopback CDP, a previously provisioned application-owned browser copy with verified scope, and supported cloud services when enabled. These require their own explicit selections. An existing external default grants no access. Cloud service lookup uses fixed provider origins. The local tests use synthetic responses and do not exercise live accounts.
- A main window registered with `selection_recovery: true` can offer a choice when a browser command is blocked. After saving, read the state again. Require a separate Retry or Cancel with the original `pending_operation_id` in `browser:resolve.operation_id`. The request expires after two minutes or when the owner disconnects or switches chats.
- For native WebKit, inspect `browser.read().elements` or `page.observe().elements` and each element’s `metadata`. Use the current observation’s `element.click()`, `element.fill(text)` or `element.keys("Shift+Tab")` when available. A fresh observation supersedes older references. Input is scoped to the main document of the selected target tab, including a background tab. These are page events and some sites require hardware input. After an `unknown_effect` result, inspect the page before taking further action.
- Child runs and automations verify their saved worker identity and restricted tool catalog before contacting a model. A pinned assignment can outlive the process. An incompatible assignment is unavailable until resolved. Other workers remain inspectable.
- The host supplies its local date, time and UTC offset when an automation starts. A delayed run sees the time it actually started. The task text and webhook input stay separate from the host's time.
- When `hello.automation_revision` is true, a regular main window can use `automation:checked:run`, `automation:checked:update` and `automation:checked:remove` for an existing task without a webhook trigger. Send the task ID, a fresh `request_id` and the reviewed row's `definition_revision` as `expected_definition`. The host checks the saved task under the same lock it uses to admit the run or make the edit. On `automation_definition_changed`, reload the list and review the new task before acting. If a run receipt is missing, look it up with `automation:run:get` using the original request ID. Do not retry with an unchecked command.
- If you customized `config/prompts/subagent.txt`, review the assignment when switching hosts. Python checks the profile template first, then the application template. The Rust host uses built-in instructions, the assigned task and context supplied by the parent. It does not apply the template override. Include any needed task-specific guidance in the assignment.
- The native host asks children to begin their final reply with `DONE`, `PARTIAL` or `FAILED`. A leading `FAILED` followed by a colon or whitespace and a nonempty explanation marks the child and its job as failed. The parent can still read the original reply and any separate outcome the child reported. Check both before considering a restart. A completed job can include a partial or untagged reply.
- For a webhook task, send a POST to the loopback host at `/hook/<token>`. Treat the per-task URL as private. Include an `Idempotency-Key` or `X-Request-ID` to identify one occurrence. The host admits up to 8,000 bytes of payload as untrusted input, with a 1 MiB request limit. The same key and admitted payload recover the same job across restart. A changed payload for that key is rejected. Without a key each request starts a new occurrence.
- When moving a stopped profile between hosts, leave queued child jobs with their original host. A host skips jobs owned by the other implementation during dispatch, cancellation and recovery. Returning to the original host can resume eligible work. Deleting a parent chat prevents either host from starting work for the retired chat.
- When you return to the Python host, a new child or an explicit restart gets its own checkpoint, even if the instructions are identical. To resume an interrupted child from an older profile, the saved run ID, task and scope must match. For a restarted child using the older checkpoint format, the saved outcome must also identify that generation. If the host cannot verify the match, inspect the child’s messages, outcome and tool receipts before starting more work. Earlier actions may already have taken effect.
- Inspect an owned child with `children:snapshot:get` and `children:detail:get`. A subscription follows the authorized chat and closes on navigation. Reconnect by requesting the current snapshot. When the host can verify the run, `native_receipts` in the detail response gives the recorded tool kinds, identifiers and outcomes for that child. Missing receipts leave the outcome unknown. A truncated list shows only the most recent entries.
- Development hosts can select absolute paths through `VARIANT1_EXECUTION_DB`, `VARIANT1_CODING_DB` and `VARIANT1_CODING_WORKTREE_ROOT`. Use separate databases for each profile. Packaged launches keep the installed path policy.
- To opt in to the peer inbox in source mode, point `VARIANT1_RUST_PEER_DISCOVERY` at a private absolute directory. The `--peer-bridge` process takes `--harness grok`, `--profile-id` and the same `--discovery-dir`. Discovery and authorization are separate from the desktop bearer token. The bridge does not wake a conversation automatically. From a main window that has opened the chat, request `peers:grok:status` to see current registrations. Detached chats must return to the main window before changing delivery. A connected row with `guarded_delivery` on the result permits an explicit change from a saved automatic wake preference to inbox only. Send `peers:grok:delivery` with the chat, request and peer IDs, the expected profile, review, connection epoch and preference revision, and both delivery modes. If confirmation is lost, refresh the view before taking another action. Install and sign in to the Grok CLI yourself.
- The source desktop can register the peer adapter for an existing Grok installation. Set `VARIANT1_RUST_GROK_EXECUTABLE` to the absolute path of a trusted executable and `VARIANT1_RUST_GROK_HOME` to a separate, existing Grok home. Also set the discovery directory above. The host ignores these setup options in a trial or installed app. Use a separate test account and home for development. The CLI receives the selected home and a minimal environment.
- When `peers:grok:status` reports `guarded_setup`, request a review with `peers:grok:setup`, the current `chat_id`, a fresh `request_id` and `review: true`. Review reads the executable and adapter files without running the CLI. Check the executable, bridge, adapter path, discovery directory and any profile change. A switch redirects future bridge connections for this Grok home. To approve within 60 seconds, send the same operation with a new request ID, the chat ID, `confirmed: true`, the returned `review_id`, `expected_profile_id` and `replace_profile_id` matching the previous profile, including an empty string on first use. The host checks the plugin list, installs the managed plugin if needed and enables it. On an unconfirmed result, inspect the installation before requesting a fresh review.
- To browse saved sessions when status reports `guarded_sessions`, request a `peers:grok:sessions` review in the current main chat. Review the executable, home and working directory. Approval within 60 seconds uses a fresh request ID, the chat ID, `confirmed: true`, the review ID and expected profile ID. Approval starts a temporary Grok leader and a client that may access the selected account. The host requests one page of up to 100 sessions, returns only IDs, titles, working directories and update times, and closes both processes. It does not open sessions or forward prompts. To read another page, include the returned opaque cursor in a new review. Changing the chat, window, workspace or executable invalidates the review.
- When status reports `guarded_launch`, use `peers:grok:launch` with a fresh request ID, the current chat ID and `review: true`. Setup must already match this profile. Omit `session_id` for a new session or choose a saved one from the latest confirmed page whose directory matches this chat. Review the account home, executable, working directory and selected session. Confirm with the same fields as a session page approval. The host rechecks a saved session before resuming it. Launch starts a Grok terminal with access to the reviewed directory and account. It does not submit a prompt. The host records the request before asking Grok to create or resume a session. If a reply is interrupted, refresh Terminal and check the session before making a new request. Closing the terminal also stops its leader.
- On Unix, `guarded_connect` allows the main window to request access to an existing Grok leader. Send `peers:grok:connect` with `review: true`, the current chat, a fresh request ID, `binding_id` equal to `session_` plus the session ID, and the row’s expected profile ID, connection epoch and review ID. Confirm the reviewed leader PID, CLI, home, workspace and session within 60 seconds using the same confirmation fields as a session page. A private client checks the leader’s roster before resuming the selected resident session. It sends no prompt. Refresh the bridge for the controller ID. To disconnect, use `disconnect: true`, the binding, current chat, a fresh request ID, expected profile, epoch and controller ID. Leaving the chat or losing the connection ends the client. The existing leader stays running.
- With `guarded_permission`, refresh `peers:grok:status` in the connected window to check `pending_permissions`. The window can review one request for up to 60 seconds. Check the complete tool details before choosing **Allow once** or **Reject once**. Approval can let Grok run the tool immediately. Send `peers:grok:permission` with `confirmed: true`, a fresh request ID, the chat, binding, permission and option IDs and the expected controller ID, connection epoch and profile ID. The receipt confirms delivery to the client. Check Grok for the outcome of the tool. The host offers no permanent permission, does not retry an uncertain response and closes the client on expiry or conflicting requests.
- The work scheduler runs registered artifact publication jobs. It checks cancellation and lease ownership before storing the result and final job state in one transaction. An existing job handle exposes `refresh()`, `wait()`, `events()` and `cancel()`. Use its returned handle’s `metadata["status"]` for the observed state. After publication, refresh the document before exporting a verified file.
- The tool registry resolves installed skills, plugin contributions and MCP servers for the calling chat. Extension subprocesses run local code. Use only trusted packages in the test profile. Search reads `config/tools.json` in that profile and is disabled without a configured provider. The local fixture tests use a scripted SearXNG endpoint. Model endpoint restrictions do not restrict network access by tools, browser pages, extensions or Python code.

### Plugin review

Starting either host preserves the installed catalog and leaves new folders
uninstalled. A regular main window with `hello.plugin_review` can use these
operations. Each sends the current `chat_id` and a fresh `request_id`.

- Use `extension-v2:review` to inspect installed versions and their activation
  and pin information. This read does not scan local folders.
- Use `extension-v2:sources` only on request to inspect candidate folders in
  the profile's `config/plugins`. Send `extension-v2:install-reviewed` for one
  reviewed item. Installation leaves that version disabled and preserves any
  existing active version.
- To change activation, read the installed inventory again. Send
  `extension-v2:confirm` with the chosen `action` of `enable` or `disable`.

For either decision echo the exact `item` and `review_id` and include a
boolean `approved`. A negative answer discards the review. An approval
expires within two minutes and can be used once on its originating socket.
If the source, installed version or pins change, read the inventory again
before deciding. Electron's explicit **Rescan** can install and enable new
plugins in bulk. Use it only with trusted folders.

On a regular main window with `hello.plugin_queue`, send
`extension-v2:review-queued` to inspect pending Python package requests
for the current chat. The response lists up to 32 eligible requests
that have never started. The digest identifies the work record. The host
does not read or hash the package files. An empty list cannot rule out
other work. Check `more` and the stopped profile's ownership report.

To cancel one request, send `extension-v2:cancel-queued` with the current
`chat_id`, a fresh `request_id`, the unchanged `review_id` and `item`,
and `approved: true`. Each plugin review replaces the previous one.
The host checks the selected record again before recording cancellation.
Look for the matching receipt with `cancelled: true`. If the connection
closes, refresh before deciding what to do. The installed catalog and
other queued requests remain unchanged.

### Worker controls and background work

The kernel in `chat:session:get` and `chat:runtime:get` describes the live
interpreter. Opening or refreshing a chat leaves a new kernel ledger free
of checkpoint signing material. For saved checkpoint, restore and capsule
details, request `kernel:continuity:get` for that chat.

For notebook controls, start with `kernel:inventory:get`. Send
`kernel:restart` with the displayed `chat_id`, positive `generation` and a fresh
`request_id`. For `kernel:interrupt`, also send the exact
`current_cell.execution_id` as `execution_id`. Check the operation and
`result.status` on the matching receipt. A busy or stale response leaves the
current execution alone. Refresh before deciding again.

When `hello.kernel_release_review` is true, the main window can request
`kernel:release:review` for its current idle chat. Send the displayed
`chat_id`, `generation`, `pid` and a fresh `request_id`. Review the notebook
and save any state you need before closing its Python process. To confirm or
decline, send `kernel:release:confirm` on the same connection within 30 seconds
with those three identifiers, the returned `review_id`, a new `request_id` and
an explicit `approved` boolean. Each review is single use. The host rechecks
the process, chat ownership, transcript, cell history and checkpoint policy
before closing. If the receipt is lost, refresh the inventory before acting.

At startup the host reads optional `action_surface.execution_limits.total` and `action_surface.execution_limits.per_chat` from the profile. Processes and terminals share these limits. Omitting a limit leaves it unrestricted. Zero blocks new starts in that scope. The model route controls tool concurrency per cell. The kernel settings `local_fanout` and `cloud_fanout` default to 1 and 8 respectively and the broker allows at most eight concurrent calls.

Use `peers.list()` for peer handles and `peers.inbox()["messages"]` for message handles. Inspect a message with `message.inspect()`. Use a unique request ID for each send or reply. After a lost response, look up the original request with `peers.inspect_request(request_id=...)` before considering another delivery.

Read `tools:get` for the viewed chat. For a native catalog on the current release, the main window can explicitly confirm `chat:runtime:catalog:reset`. When `catalog.idle_reset_supported` is true, reset can keep an idle Python process alive and revoke its old tool handles. Otherwise, save any needed state and release the idle kernel first. A structural update with `chat:runtime:catalog:rebase` always requires a released kernel. After release, read `tools:get` again. Both commands require the chat ID, a fresh request ID and the exact source release, target release, mount revision and control generation from that read. A stale request leaves the catalog unchanged.

- Native mode reads `action_surface.kernel` in the profile configuration at startup. This includes concurrency, worker limits, timeouts, idle and absolute lifetimes, and checkpoint defaults. The host polls the existing session control record for operator changes to `stop_new_kernels` and `freeze_mutation`. A missing or unreadable previously observed record closes both gates.
- Inspect continuity with `session.continuity()`. A chat can opt in with `session.configure_continuity(checkpoint_enabled=True, restore_on_boot=True)`. Save a checkpoint before restarting if you need Python state restored. `session.checkpoint()` and `session.restart()` enqueue work. Waiting in the requesting cell returns a deferred receipt so the cell can finish. Inspect the job after the cell exits. The scheduler rechecks the current lease and retries only a busy response before the operation starts. A lost result never triggers an automatic repeat.
- Automatic restore requires the same CPython version down to the patch, operating system, architecture, runtime profile, tool catalog, environment and workspace. A source environment and a frozen worker can have different Python patch versions. If this check blocks a cell, the cell has not run. Keep the stopped profile copy and reopen it in the original environment to recover the saved variables. To continue with an empty notebook instead, open **Context → Python**, turn off automatic restore and submit the cell again. Chat history remains available. A later checkpoint can replace the saved one.
- Restore and fork operations check ownership, workspace compatibility and generation. A fork also checks the source chat. Mutation starts disabled. The UI must send an explicit idle-chat change with the current revision. A missing snapshot store with outstanding checkpoint references blocks enabling Mutation. Turning authoring off leaves installed tools available.
- Peer inbox reads and sends are scoped to the requesting chat. Receiving a note does not start a model turn. Scheduled and manual automations and child assignments use separate headless runtimes. Children inherit a pinned route and workspace, cannot spawn grandchildren and cannot interact with a desktop. Use a fresh explicit restart to rerun a child. Manual automation requests have durable receipts so a reconnect can check the job without another send.
- Extension installation and promotion validate the source before activation. The native scheduler owns `extension.package.native.v2` jobs. The desktop sees the existing package operation name. Let jobs finish before switching hosts because each scheduler processes its own package jobs.

### Interrupted work when changing hosts

If the previous Python host stopped after a complete chat answer was settled,
**Review reply → Finish saving** can save the original pair of messages.
It requires the same chat head, original input, complete reply, matching
receipts and a fresh review. It does not run the model or any tool again.
If the records disagree or a tool outcome is uncertain, keep both profiles
intact and inspect the receipts in the profile that recorded the work.

An interrupted model call or unfinished tool step remains with the previous
host. A request such as `continue` or `resume the previous task` in that chat
cannot start a replacement call. Stop the native host and
[compare the profiles](#return-to-the-previous-app) before returning to the
previous app. If you choose to submit different work in
the same chat, a newer saved reply supersedes recovery of the older run there.

### Interactive turns and context

To inspect evidence in the current chat, send `external-context:request` with
the current `chat_id`, a fresh `request_id` and the chosen `operation`. Match
all three on `external-context:result` from the same connection. Discard late
results after changing chats. For the chat's own records, omit `child_id` and
check that each `source_chat_id` matches the chat.

- `views` lists saved views, newest first. Pass its opaque `next_cursor` as
  `after` for another page. `status` returns counts for one `view_id`.
- `capture` saves a new view of the currently retained records. `refresh`
  takes a `view_id` and saves another view. Both persist in the profile,
  including a trial copy. Check the saved list after a lost reply.
- `read` and `search` take a `view_id`, an optional `kind` of `message`,
  `cell` or `snapshot`, and a numeric `after` starting at zero. Use the
  returned cursor for later pages of the same query. Search accepts up to
  1,000 characters. It covers retained text and snapshot metadata.
- `expand` takes a `view_id`, a `source_id` from that view and an `offset`
  in Unicode characters. Use `next_offset` for the next portion. For a
  Python cell, `part` selects `source`, `result`, `text` or `output`.
  Looking up a saved cell does not launch a kernel or rerun code.

Offer `export` only in the native main window when both `context_export`
and `context_export_owner` are `true` in its current `hello`. The second flag
indicates that the host checks window ownership when saving. Keep the
viewer available on older hosts. Load the chat on this connection first.
If the chat is detached, dock it before exporting. After reconnecting or
moving the chat between windows, review the export again. A trial can
write the file outside the copy.

Show the operator the saved view, format and full destination before asking
for confirmation. The export includes retained text, which can be sensitive.
It omits referenced binary files.

- Send the current `chat_id`, the saved `view_id`, a fresh `request_id` and
  `format` (`markdown` or `jsonl`). Include `user_initiated: true` and
  `overwrite: false`. If supplied, `session_id` must match the chat.
- Use exactly the same approved absolute filename for `path` and
  `approved_path`. Choose a new file outside the active profile in an
  existing directory. Ask for a corrected path if it has a trailing
  separator, empty component, `.`, `..`, surrounding whitespace or hidden
  controls. On Windows use a local drive. On macOS the receipt may show
  the equivalent `/private` path for `/tmp`, `/var` or `/etc`.
- Check the matching success receipt for the view, format, saved path,
  `bytes`, `sha256` and `omission_count`. A refusal uses
  `context_export_refused`. If the file already exists,
  `context_export_exists` leaves it in place.
- A lost reply or `context_export_unconfirmed` with
  `outcome_unconfirmed: true` means the file may already exist. Inspect
  the destination before making another choice. Never retry automatically
  or fall back to the older export route.

The model receives a compact JSON result for each completed Python cell. This includes the chat, execution and generation identifiers, status, execution count and output text. Errors, artifact references and termination requests accompany the result when present. Shortened output includes truncation details and the available evidence reference. Full records, including runtime metadata and namespace changes, stay in local kernel history. A failed history write sets `history_available` to false in the reply. Category-only selections keep their own response format.

To compare tool replies, run `backend/.venv/bin/python -IB backend/tests/benchmark_native_host.py --rust-host "$PWD/target/release/variant1-host" --chats 1 4 --rounds 2`. The loopback fixture checks the projected results and runtime profile with a real CPython worker in each chat. On Apple Silicon, median warm reply size fell from 2,038 bytes at `be61ecf` to 762 bytes with compact replies. Each host produced ten warm replies. The Python host sent 488 bytes in this workload. These are wire sizes for this fixture. Provider token counts depend on the model.

- Reconnect with `chat:execution:get` using the original ticket, run and admission. The response includes the queue, active pause state, known tool outcomes and settlement. Do not send an uncertain tool call again. Pause applies at a safe boundary. Steering input precedes queued follow-ups. After cancellation a parked message needs explicit continuation with the current queue revision.
- A submitted goal can continue after a successful, durable turn while its owner is connected. Stop pauses the goal. Usage is attributed at each model request. A completed or budget-limited goal cannot start another automatic turn. An assignment can submit an outcome in its own child interpreter. A child report records the source of the claim without certifying the result.
- The session budget applies to the chat across goals. Read `budget_limits`, `budget_used`, `continuation_state` and `budget_blocker` from the current session’s `runtime` or request a fresh snapshot with `chat:runtime:get`. Match the chat and request before displaying a refresh. A hold can reflect a reached limit, a saved pause or pending child usage. The host includes settled child charges in the parent’s totals. Missing usage leaves the amount unknown. An invalid budget can block new turns even when both counter maps are unavailable.
- `session.context()` captures a scoped view of the transcript and kernel records. Use `view.search(query="fixture")` and `view.expand(source_id=...)` on that view. Refresh creates another view. The operator protocol `external-context:request` can export a selected view from the main window to a new file. It requires an explicit `user_initiated` action, the same absolute destination in `approved_path` and `path`, and a `view_id`. Choose `jsonl` or `markdown`. Existing files are preserved.
- A model input that exceeds the configured budget stops before dispatch. The composer distinguishes the latest measured input from the estimate for a later request. The current workspace and tool information are rebuilt for each request and stay out of the saved transcript.

This is a development milestone. Live account flows, desktop audio playback, outstanding capabilities, desktop parity and release packaging still need qualification. The platform integration checks above have been run on Apple Silicon macOS. The [Windows x64 report](WINDOWS_NATIVE_QUALIFICATION.md) and [Linux x64 report](LINUX_NATIVE_QUALIFICATION.md) record the subsets verified on Windows and Linux and the remaining gaps.
