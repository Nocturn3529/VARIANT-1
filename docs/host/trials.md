# Profile copies, trials and comparisons

[Host guide](../NATIVE_HOST.md) · [First launch, profiles and quitting](../desktop/start.md)

References to Electron and the Python host describe older builds and their
saved profiles. The [current app](../NATIVE_MIGRATION.md) runs Rust services
and keeps CPython for worker tasks.

- [Copy data from an installed Electron app](#copy-data-from-an-installed-electron-app)
- [Copy an Electron development profile](#copy-an-electron-development-profile)
- [Create a trial copy](#create-a-trial-copy)
- [Check a copy before a trial](#check-a-copy-before-a-trial)
- [Open a copy with background work paused](#open-a-copy-with-background-work-paused)
- [Compare chat history after a trial](#compare-chat-history-after-a-trial)
- [Return to the previous app](#return-to-the-previous-app)

## Copy data from an installed Electron app

Quit both apps and stop other writers. Keep a separate backup. Use the installed Electron app’s user data directory, which contains `config` and `data`. Choose a new private destination outside the source and both installations.

The host inside a [verified staged application](testing.md#test-a-relocated-installation) can check and copy the data offline. The commands below use macOS paths. On Linux or Windows use `bin/variant1-host` or `bin/variant1-host.exe` in the staged application. Run from outside the installation.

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

## Copy an Electron development profile

An older Electron source checkout can contain app data. Quit both apps, stop any other writers and keep an independent backup. From that checkout, use these commands with a new private directory outside it.

```sh
cargo native --check-development-profile --verify-upgrade
cargo native --copy-development-profile "/absolute/path/to/trial"
cargo native --check-development-profile --verify-copy "/absolute/path/to/trial" --verify-upgrade
```

The development copy includes the existing `config`, `data`, `models`, `attachments`, `artifacts` and `terminals` directories. These can contain private credentials, files and model weights. The report identifies the scope as `development`. Verification checks the selected source directories against the **entire** destination, including empty directories. Extra destination files fail the comparison.

Source files outside those directories, logs, `.env`, installed runtimes, dependency caches and external projects stay where they are. The report lists the directories it found. A `development_runtime_excluded` warning means a local `runtime` entry exists. The copy skips it, including any installed engines and virtual environments. Back up anything you need from those locations separately. Review warnings about custom paths, external resources and saved credentials before opening the trial. A symlink or linked file within the selected data can block the copy.

After a successful comparison, follow [Open a copy with background work paused](#open-a-copy-with-background-work-paused). After quitting, use `cargo native --check-development-profile --verify-history "/absolute/path/to/trial"` to check conversation continuity. The normal launcher still refuses to use the checkout as a native profile.

## Create a trial copy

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

## Check a copy before a trial

Create an independent, private copy while both hosts are stopped. Before opening the copy, compare its contents with the source.

```sh
cargo native --check-profile "/absolute/path/to/source" --verify-copy "/absolute/path/to/copy"
```

Both directories must pass inspection. The comparison reads every regular file, including local models and private settings. It checks relative names, directories including empty ones, lengths and file bytes. The `verified_copy` field reports file, directory and byte counts. Review any warnings on the source, particularly missing ownership locks. No file contents, paths or digests appear in the report.

An unavailable copy, differences, overlapping trees, links, special files or a detected concurrent change block verification. Keep both hosts closed until it finishes. The check does not validate permissions, extended attributes or references outside the profile. Restrict access to the copy separately.

Use the disposable copy for the trial. Quit the native app and [compare the two stopped profiles](#return-to-the-previous-app) before returning to the prior app.

To check whether the old model credentials can be opened, explicitly add `--verify-model-key "/absolute/path/to/secretstore.key"` on macOS or Linux. Use the private key file from the original installation. On Windows run as the original user and add `--verify-model-key current-user` to use that account's DPAPI protection. Never supply a key value. This optional check decrypts the saved model keys, pool entries and OAuth access and refresh tokens in memory. It never copies a key, enables access or tests the account online. It does not check messaging credentials.

`model_key_check` reports `verified` if every stored token opens and `no_saved_tokens` when no tokens were available to test. A missing key, unreadable token or unsafe file blocks verification. A successful check still requires a separate review of credential access.

## Open a copy with background work paused

Use a verified copy in an isolated environment for the first launch. Keep the original closed. Give the source launcher the absolute path of the existing copy.

```sh
cargo native --check --trial-profile "/absolute/path/to/new-copy"
cargo native --trial-profile "/absolute/path/to/new-copy"
```

The first command checks the trial path before testing the worker or building the desktop and host. It rejects the regular app profiles, the checkout, and their parents and subdirectories. It does not open the copy or verify its contents. Use [the profile comparison](#check-a-copy-before-a-trial) to check the data.

For a [staged native application](staging.md#stage-a-private-native-application-with-cargo), quit the running app and start the desktop executable directly. For example, on macOS run the following command.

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

## Compare chat history after a trial

For a window with a summary of both profiles, quit both apps, then run `cargo native --compare-profiles` or `npm start -- --native --compare-profiles`. For a [staged application](staging.md#stage-a-private-native-application-with-cargo) pass `--compare-profiles` as the only argument to `variant1-desktop`. On macOS the executable is inside `Contents/MacOS`. The comparison window opens without starting a chat service or choosing either profile.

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

## Return to the previous app

An older installation keeps its own profile. Start it separately with its matching data. This checkout has no Electron launch command and does not import changes from a trial.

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
4. To revisit the trial, supply the same `--trial-profile` path. To resume the original, first review its [startup settings](profiles.md#review-what-can-run-after-startup). Keep the trial closed. Reopening an older app can resume queued work and external services.
