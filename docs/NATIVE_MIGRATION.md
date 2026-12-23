# Rust migration and rollback

The desktop, host, runtime and release packager now have one launch path.
Use `npm start`, `npm run dev` or `cargo native`. Remove old host selectors
from shell and IDE launch settings. The flags `--electron`, `--python` and
`--adapter` are rejected. No application service starts if setup fails.

## Which process owns the work?

| Component | Responsibility |
| --- | --- |
| [Desktop](../rust/desktop) | Window lifecycle, local UI, approval and a verified connection to the selected host |
| [Host](../rust/host) | Loopback listener, profile locks, authenticated requests, model routing and turn recovery |
| [Runtime](../rust/runtime) | Storage, jobs, tool dispatch, worker supervision, accounting and provider integrations |
| [CPython worker](NATIVE_WORKER.md) | Persistent chat interpreters and the worker roles below |

The [worker directory](../worker) holds the CPython worker, pinned environments
and [integration fixtures](../worker/tests). The [PDF fonts](../assets/fonts/pdf) live under `assets/`. The Python HTTP service, its private transport and
the Electron build have been removed. Offline tools still recognize older
profile layouts.

## Which Python code still runs?

The native app keeps CPython for code that agents and users run. The
[worker entry point](../worker/kernel_runtime/native_worker.py) selects
the worker role. The [worker inputs](../worker/worker_sources.txt)
include the protocol, build recipe and dependency locks. Keep this contract
when changing worker code.

| Work | Rust owner | Python code |
| --- | --- | --- |
| A chat’s persistent interpreter and cell output | [Kernel worker](../rust/runtime/src/kernel/worker.rs) | [REPL](../worker/kernel_runtime/repl_worker.py) |
| Python tool authoring and validation | [Mutation worker](../rust/runtime/src/mutation_worker.rs) | [Authoring worker](../worker/kernel_runtime/mutation_worker.py) |
| Extension dependencies | [Installer launch](../rust/runtime/src/extensions/launch.rs) | The source app uses `python -m pip`. The [packaged worker](../worker/kernel_runtime/native_worker.py) runs `--extension-install install` with its bundled pip. |
| Installed extension code | [Extensions](../rust/runtime/src/extensions.rs) | [Extension entry point](../worker/extensions/worker_entry.py) |
| Speech engine discovery and optional synthesis | [Speech](../rust/runtime/src/speech.rs) | [Speech worker](../worker/kernel_runtime/speech_worker.py) |

The source app uses the checkout’s Python environment. A staged native app
uses a [frozen worker](NATIVE_WORKER.md) and can run outside the checkout.
Tests use synthetic records or authenticated Rust host requests. A worker
runs with the local user's permissions. Use disposable profiles and trusted
code for tests.

## What survives a host change?

- Quit the current writer before taking a backup. Keep the original profile
  and installer together. A copy cannot transfer live interpreter memory
  or undo an external action.
- [Verify a separate trial](host/trials.md#check-a-copy-before-a-trial).
  Start it with `--trial-profile`. Jobs stay paused, but an explicit turn
  can still run code or contact a provider.
- [Compare stopped profiles](host/trials.md#compare-chat-history-after-a-trial).
  Trial changes stay separate. Confirm pending inputs, settings, work,
  credentials and external effects independently.
- Inspect `work_recovery.host_review` and [interrupted work](host/work.md#interrupted-work-when-changing-hosts).
  A job owned by an older service is not permission to repeat an effect.
  Preserve its receipts for manual reconciliation.
- To return, close the candidate, retain a separate copy of any new work
  and restore the verified earlier app with its original profile. Earlier
  Electron installations must be run separately from this source tree.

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
[21 December 2026 Linux delivery](evidence/linux-native/2026-12-21/README.md) adds a
verified native AppImage packager, a user-space XDG installer with rollback and
recovery, and a Linux system tray. Publisher signing, automatic update delivery,
unattended recovery, and native desktop-control action sessions still need
separate release tests.

### Platform follow-up

Check the same revision on both machines. Run `npm start -- --check` and
`npm run dev -- --check` in a worker-only checkout. Then test a normal
launch, a second launch and a clean quit. Confirm that an obsolete service selector fails before a window opens.

- **Windows x64** — Keep Chromium logs out of the verified installation.
  Recheck the installed tree after browsing and a slow download. Exercise
  the native installer, shortcuts, upgrade, interrupted rollback and
  uninstall. Repeat the project file, CRLF and attachment checks below.
  Exercise [manual WebView2 tabs](desktop/browser.md#browse-in-a-windows-chat)
  and managed Chromium separately, including chat isolation and download cancellation.
- **Linux x64** — Exercise the native package, desktop entry, icon and tray
  on Wayland and X11. Include the managed browser if shipping it. Check
  installation, upgrade, interruption in both directions, rollback and
  uninstall using that same package. Repeat the attachment checks below.

### Release evidence

1. [Build and relocate the worker](NATIVE_WORKER.md#check-a-relocated-build).
   Check that the app still launches after the installation moves.
2. [Rehearse a native rollback](host/testing.md#rehearse-a-native-rollback)
   with the production desktop, host and worker. Check the original profile,
   conversation, tool receipts, budget entries and one-time cell effect.
   Include `--first-launch` and `--second-launch` to check the default
   profile and activation of an existing window. Include the previous
   release's staging report, trusted hashes and relocated app to check its
   own host and worker after a return.
3. [Run the desktop fixtures](host/rollout.md#rehearse-a-release-on-a-desktop)
   with the same host and worker. Include the settings and managed browser
   checks for builds that ship that browser. Include `--compare-profiles`
   to check both offline windows. Keep normal quit and forced exit results
   separate.
4. [Verify the saved results](host/rollout.md#check-saved-desktop-results)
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

Check [Review changes](desktop/workspace.md#review-local-git-changes) with Git for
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
