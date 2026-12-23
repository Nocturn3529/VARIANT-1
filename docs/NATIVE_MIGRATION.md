# Rust migration and rollback

`npm start` and `npm run dev` launch the [Rust app](NATIVE_DESKTOP.md#try-the-native-desktop).
The first run creates a dedicated native profile if one does not exist.
Starting fresh requires no import or replay of old work. Quit Rust and use
`npm start -- --electron` with the Rust host selectors unset to open
the legacy app with its Python server.
New [release candidates](RELEASING.md) use the same native stack. Earlier Electron packages keep their own launch path.
The two desktops have separate default profiles. For a trial with existing chats,
stop the original app and [make a copy](NATIVE_HOST.md#create-a-trial-copy).
Leave the original closed during the trial. [Compare both stopped profiles](NATIVE_HOST.md#return-to-the-previous-app)
before switching back. Use `cargo native --compare-profiles` for a separate
comparison window. Electron opens its usual profile. Chats and changes saved only
in the trial stay there.

## Which process owns the work?

The [Rust entry point](../rust/host/src/main.rs) has two service paths.
In native mode the [Rust host](../rust/host/src/native.rs) opens the stores
and runs the agent loop. In [adapter mode](../rust/host/src/adapter.rs)
it starts a private Python service. Qualify native mode with the Rust desktop.
Adapter results exercise a different path.

| Responsibility | Native implementation | Python path kept for Electron and rollback |
| --- | --- | --- |
| Host startup, profile locks and shutdown | [Host](../rust/host/src/main.rs), [profile owner](../rust/host/src/profile_owner.rs) | [Server](../backend/server.py), [profile owner](../backend/host_profile_owner.py) |
| Chat turns, context, history and usage | [Sessions](../rust/host/src/sessions.rs), [turns](../rust/host/src/native/turn.rs), [usage](../rust/host/src/native/usage.rs) | [Service composition](../backend/host_runtime_builder.py), [chat storage](../backend/chat_sessions/repository.py) |
| Models, credentials and routing | [Models](../rust/host/src/models.rs), [credentials](../rust/host/src/credentials.rs), [recovery](../rust/host/src/native/recovery.rs) | [Router](../backend/llm_router.py), [recovery](../backend/llm_recovery.py) |
| Job leases, child agents and automations | [Work service](../rust/host/src/workspace/service.rs), [children](../rust/host/src/native/children.rs), [automations](../rust/host/src/workspace/automations.rs) | [Work store](../backend/work_fabric/repository.py), [children](../backend/session_catalog/children.py) |
| Tool admission, kernel lifetime and receipts | [Broker](../rust/runtime/src/broker.rs), [kernel manager](../rust/runtime/src/kernel.rs) | [Tool services](../backend/host_services.py), [kernel manager](../backend/kernel_runtime/manager.py) |
| Browser, desktop, messaging and extensions | [Browser](../rust/host/src/native/browser.rs), [desktop](../rust/host/src/native/desktop.rs), [gateway](../rust/host/src/gateway.rs), [extensions](../rust/runtime/src/extensions.rs) | [Runtime builder](../backend/host_runtime_builder.py), [startup](../backend/server_lifespan.py) |

## Which Python code still runs?

The native app keeps CPython for code that agents and users run. The
[worker entry point](../backend/kernel_runtime/native_worker.py) selects
the worker role. The [worker inputs](../backend/worker_sources.txt)
include the protocol, build recipe and dependency locks. Keep this contract
when retiring Python server code.

| Work | Rust owner | Python code |
| --- | --- | --- |
| A chat’s persistent interpreter and cell output | [Kernel worker](../rust/runtime/src/kernel/worker.rs) | [REPL](../backend/kernel_runtime/repl_worker.py) |
| Python tool authoring and validation | [Mutation worker](../rust/runtime/src/mutation_worker.rs) | [Authoring worker](../backend/kernel_runtime/mutation_worker.py) |
| Extension dependencies | [Installer launch](../rust/runtime/src/extensions/launch.rs) | The source app uses `python -m pip`. The [packaged worker](../backend/kernel_runtime/native_worker.py) runs `--extension-install install` with its bundled pip. |
| Installed extension code | [Extensions](../rust/runtime/src/extensions.rs) | [Extension entry point](../backend/extensions/worker_entry.py) |
| Speech engine discovery and optional synthesis | [Speech](../rust/runtime/src/speech.rs) | [Speech worker](../backend/kernel_runtime/speech_worker.py) |

The source app uses the checkout’s Python environment. A staged native app
uses a [frozen worker](NATIVE_WORKER.md) and can run outside the checkout.
The test driver still needs a checkout to prepare fixtures, run the old
server and verify results. A packaged worker has the local user’s permissions.
Use a disposable profile and trusted code for these checks.

## What survives a host change?

- Stop the current writer before opening another host. A copy preserves
  saved history and receipts. It cannot transfer a live interpreter or undo
  an external action.
- [Verify the stopped copy](NATIVE_HOST.md#check-a-copy-before-a-trial)
  and review the startup findings. A trial pauses background work.
  A turn you send explicitly can still run code or contact its chosen provider.
- [Compare the history](NATIVE_HOST.md#compare-chat-history-after-a-trial)
  after quitting. When the Python host opens the same data, the child inventory can show saved
  native child status. Inspect that child in the native app for its full
  report. Each host resumes its own eligible child jobs.
- Check `work_recovery.host_review` in the [upgrade rehearsal](NATIVE_HOST.md#inspect-a-stopped-profile)
  for each profile. A child job needs a matching owner, parent, generation
  and scope. If a link is missing or conflicts with another assignment,
  preserve the job and child records together for review. Starting Python
  again can also resume queued installs, model launches or extension requests.
- Check [interrupted work](NATIVE_HOST.md#interrupted-work-when-changing-hosts)
  before trying again. An unconfirmed installer may have changed files.
  Inspect the installation before requesting another one.

## Checks before switching distributed packages

Keep the source revision and build hashes with the results for each target.
Run these checks separately on Apple Silicon macOS, x64 Windows and x64 Linux.
A cross-build checks compilation. A desktop result requires a graphical
session on the target.

The [Windows x64 qualification report](WINDOWS_NATIVE_QUALIFICATION.md) and the
[Linux x64 qualification report](LINUX_NATIVE_QUALIFICATION.md) record the
source revisions, local builds, failed attempts and reruns. Their launch
instructions describe the defaults at those revisions. Their manual
replacement rehearsals cover verified folders and PAX `.tar.gz` archives. The
[21 December 2026 Linux delivery](linux-native/2026-12-21/README.md) adds a
verified native AppImage packager, a user-space XDG installer with rollback and
recovery, and a Linux system tray. Publisher signing, automatic update delivery,
unattended recovery, and native desktop-control action sessions still need
separate release tests.

### Platform follow-up

Check the same revision on both machines. Run `npm start -- --check` and
`npm run dev -- --check` in a worker-only checkout. Then test a normal
launch, a second launch and a clean quit. In a separate full development
environment, check the explicit `--electron` fallback with host selectors
unset.

- **Windows x64** — Keep Chromium logs out of the verified installation.
  Recheck the installed tree after browsing and a slow download. Exercise
  the native installer, shortcuts, upgrade, interrupted rollback and
  uninstall. Repeat the project file, CRLF and attachment checks below.
  Exercise [manual WebView2 tabs](NATIVE_DESKTOP.md#browse-in-a-windows-chat)
  and managed Chromium separately, including chat isolation and download cancellation.
- **Linux x64** — Exercise the native package, desktop entry, icon and tray
  on Wayland and X11. Include the managed browser if shipping it. Check
  installation, upgrade, interruption in both directions, rollback and
  uninstall using that same package. Repeat the attachment checks below.

### Release evidence

1. [Build and relocate the worker](NATIVE_WORKER.md#check-a-relocated-build).
   Check that the app still launches after the installation moves.
2. [Rehearse a return to Python](NATIVE_HOST.md#rehearse-a-return-to-the-python-host)
   with the production desktop, host and worker. Check the original profile,
   conversation, tool receipts, budget entries and one-time cell effect.
   Include `--first-launch` and `--second-launch` to check the default
   profile and activation of an existing window. Include the previous
   release's staging report, trusted hashes and relocated app to check its
   own host and worker after a return.
3. [Run the desktop fixtures](NATIVE_HOST.md#rehearse-a-release-on-a-desktop)
   with the same host and worker. Include the settings and managed browser
   checks for builds that ship that browser. Include `--compare-profiles`
   to check both offline windows. Keep normal quit and forced exit results
   separate.
4. [Verify the saved results](NATIVE_HOST.md#check-saved-desktop-results)
   together with the handoff report and the independently recorded hashes.
   Retain any initial failures alongside later runs.

The fixtures cover loopback providers and disposable data. Record separate
results for signing, platform key storage, live services and device permissions
before claiming support for them. The [Windows x64 qualification guide](WINDOWS_NATIVE_QUALIFICATION.md)
covers the native MSI. The [release process](RELEASING.md) checks the ZIP, MSI and AppImage on their target platforms before drafting a release.

### Check Windows project files

Run `cargo test --locked -p variant1-workbench-files` on Windows. The
[read-only file checks](../rust/workbench-files/src/windows/tests.rs) cover
a replaced project, a replaced file, a hard link and the 512 KiB limit.
The [Windows backend](../rust/workbench-files/src/windows/disk.rs) compares
the volume and [file identifier](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)
from the listing with the opened file. Run the
[save tests](../rust/workbench-files/src/windows/disk/editor/tests.rs)
on a local Windows drive. Check that two consecutive saves succeed and
that an external edit, replaced folder or additional hard link blocks
the next save. Use a disposable project for the desktop `--files` check.
Keep the conflict screenshot for both normal and abrupt exits.

The editor uses [ReplaceFileW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew)
with a backup in the same folder. A file with permissions that differ
from the new temporary file can be opened but cannot be saved here.
If a save is unconfirmed, copy the draft elsewhere and compare the target
with the named temporary file and backup before making further changes.

Check [Review changes](NATIVE_DESKTOP.md#review-local-git-changes) with Git for
Windows in the standard `Program Files\Git\mingw64\bin` location. Use a disposable
repository on a local drive. Stage an edit, edit the file again and check that
each view shows the right change. Repeat in a linked worktree. Compare an
unchanged CRLF file against Git for Windows and record any differences in line
ending handling. The desktop reads a private copy of the index and skips personal
Git settings. Check that refreshing the review leaves the original index and
working files unchanged.

### Check attachments on Windows and Linux

Start a draft with **+ → Choose files…**. Enter a local folder path, select
two files and verify the attachment names. Open the chooser again and replace
a file after listing it. Confirm that choosing the old entry cannot add the
replacement. Paste a small image into the focused message box, then switch chats. Confirm
that the attachments stay with the first draft. Remove the files without
sending the message.
