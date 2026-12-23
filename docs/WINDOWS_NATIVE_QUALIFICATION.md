# Windows x64 native qualification

The dated sections describe the builds tested at the named commits. Their
commands use the paths and launch options available at the time. See the
[original records](evidence/README.md) for the captures. For this checkout,
use [source setup](SETUP.md) and the [Rust release process](RELEASING.md).

Use the verified `native-windows` artifact for the per-user upgrade from
0.1.106 to 0.1.107. Record the new registration and rollback results separately
from the earlier runs below. The cancellation harness requires a dedicated QA
pair and will refuse the standard MSI.

## 22 December 2026 · MSI registration and rollback

The [registration report](evidence/windows-native/2026-12-22-msi-registration/README.md) covers the original unsigned x64 MSIs on one disposable Windows account. Windows Installer upgraded 0.1.104 to 0.1.105, restored the previous installation after a rejected upgrade, repaired a missing worker manifest and removed both versions. Both shortcuts launched the installed app. A separate QA package family covered cancellation before and during installation.

The `pinned_source_sha256` values in [the package records](evidence/windows-native/2026-12-22-msi-registration/packages.json) use the earlier JSON files as checked out on Windows with CRLF line endings.

## 22 December 2026 · Browser panel and managed downloads

The [browser follow-up](evidence/windows-native/2026-12-22/README.md) covers the source-mode temporary path fix, Windows WebView2 tab isolation, download review, cancellation and recovery. See [Browse in a Windows chat](desktop/browser.md#browse-in-a-windows-chat) for the controls and the distinction between the manual pane and managed Chromium.

## 21 December 2026 · Native delivery

The [Windows delivery report](evidence/windows-native/2026-12-21/README.md) records the
tested source, MSI versions, hashes, regression counts, and limits. Earlier
sections describe the builds on their respective dates. The current checkout
starts Rust with `npm start` and `npm run dev`. The native application keeps
the CPython execution worker. The December builds offered `npm start -- --electron` in a fully
provisioned checkout. The [current launcher](NATIVE_MIGRATION.md) rejects that option.

## Build a Windows x64 MSI

Use x64 PowerShell 7, the MSVC Rust toolchain and Windows SDK, CPython 3.13,
Node, and the [WiX 3.14.1 binaries](https://github.com/wixtoolset/wix3/releases/tag/wix3141rtm).
Start at the repository root. Choose a fresh absolute work directory outside
the checkout. Supply a trusted WiX directory. Keep the worker build venv
separate from the development environment.

```powershell
$msiVersion = (Get-Content .\package.json -Raw | ConvertFrom-Json).nativeMsiVersion
$work = 'C:\v1-build'
$wix = 'C:\tools\wix314'
New-Item -ItemType Directory -Path $work
npm run setup:worker
npm start -- --check
npm run dev -- --check
cargo build --workspace --release --locked --target-dir "$work\host"
cargo build --release --locked --manifest-path rust/desktop/Cargo.toml --features bundled --target-dir "$work\desktop"
py -3.13 -m venv "$work\freeze"
$py = "$work\freeze\Scripts\python.exe"
Push-Location worker
& $py -m pip install -r requirements-build.lock -r requirements-worker-build.lock
& $py -m pip check
& $py -IB -m PyInstaller --clean --workpath "$work\build" --distpath "$work\worker" variant1_worker.spec
Pop-Location
```

The run below includes the optional managed browser and desktop driver.
Use a separate clean source with the pinned Playwright venv and Chromium
payload, and a verified driver directory. A worker-only checkout does not
provide those inputs. See [native staging](host/staging.md#stage-a-private-native-application-with-cargo).
Omit the corresponding switch for a lean package. Keep the verification
host and JSON record outside the stage. Stop at any nonzero command exit.

```powershell
$verifier = "$work\host\release\variant1-host.exe"
$app = "$work\app"
$record = "$work\stage.json"
& $verifier --stage-installation `
  --desktop "$work\desktop\release\variant1-desktop.exe" `
  --worker "$work\worker\bin\variant1-worker.exe" --out $app `
  --managed-browser-from C:\v1-clean-browser --desktop-driver-from C:\v1-clean-driver > $record
& $verifier --verify-installation $app --record $record
$hostHash = (Get-FileHash $verifier -Algorithm SHA256).Hash.ToLowerInvariant()
$treeHash = (Get-Content $record -Raw | ConvertFrom-Json).tree_sha256
$build = @('--app',$app,'--record',$record,'--host',$verifier,'--host-sha256',$hostHash,
           '--tree-sha256',$treeHash,'--wix',$wix,'--msi-version',$msiVersion)
& $py -IB scripts/tests/test-native-windows-package.py
& $py -IB packaging/windows/build-native-windows.py @build --out "$work\VARIANT-1-$msiVersion-x64.msi"
```

Pin the host and stage hashes as soon as the build is trusted. Compare them
with an independent build record when packaging another machine's output.
The builder checks the full stage before and after WiX. It writes a sibling
`.msi.json` receipt. Keep both files and the trusted verifier for repair or
rollback. The MSI is unsigned. The numeric MSI version orders installations
independently of the app's prerelease string. Give every changed payload a
new, increasing three-field version. Never reuse a version for different bytes.

## Install and maintain a local build

Check the MSI SHA-256 against the trusted receipt. Quit the app before
maintenance. Open the MSI for interactive setup, or use `msiexec.exe /i` with
the absolute package path. The per-user layout is
`%LOCALAPPDATA%\VARIANT-1 Native Desktop\<msi-version>\app`. Its sibling
`installation.json` is the verification record. The Start Menu and Desktop
shortcuts open the bundled Rust desktop. The separate default data directory
is `%LOCALAPPDATA%\VARIANT-1 Native`. Setup does not import conversations.

Run the next MSI to upgrade. Setup writes a distinct version directory,
invokes its embedded host verifier, and schedules removal of the preceding
product after the new files have passed verification. An extra file in the
candidate tree fails verification. Preserve failed inputs and inspect the
MSI log before retrying. Repair a missing packaged file with
`msiexec.exe /faums "C:\path\candidate.msi"`. Uninstall through Installed
apps or `msiexec.exe /x "C:\path\candidate.msi"`. To return to a previous
build, uninstall the newer product, check the earlier MSI against its
retained digest, install it, and verify its directory using the earlier
external host and record. This restores application files. It does not
roll back user data. There is no automatic release feed or in-app MSI update.

### Exercise a disposable pair

Build two distinct stages from compatible Windows revisions. Choose one
fresh `$id = [guid]::NewGuid().ToString('N').Substring(0,12)`. Append
`--test-id $id` to both builder invocations, with different numeric versions
and new output filenames. This separates the test family, registry entries,
installation path and shortcuts from normal builds. The following check
requires real Windows Installer access and temporarily installs those two
test packages for the current user. Supply the matching external host for
each. Use trusted digest values from their build receipts.

```powershell
$pair = @('--previous',$oldMsi,'--previous-sha256',$oldHash,'--previous-host',$oldHost,
          '--candidate',$newMsi,'--candidate-sha256',$newHash,'--candidate-host',$verifier,
          '--out',"$work\msi-results")
& $py -IB scripts/tests/test-native-windows-msi.py @pair
```

For application checks, append `--pause`, run the installed build under a
disposable `VARIANT1_NATIVE_DATA_DIR` and isolated home, close it, then run
the identical command with `--finish` instead of `--pause`. Add `--startup`
on a full run or at finish to exercise regular, trial and first launches on
the clean candidate. This needs a graphical desktop and the full development
test dependencies in the interpreter running the script. The harness
validates registration and both shortcuts, interrupts through the MSI
progress callback, forces a verification failure, repairs the worker
manifest and records the installation hashes in `checks.json`. A stopped
installer service or power loss is outside that callback test.

## 18 December 2026 · Windows fixes and integration with PR #31

The [updated Windows results](evidence/windows-native/2026-12-18/README.md) cover the four review fixes on `d39ee46c` and a private integration with PR #31 at `e7f3bcfe`. The tested combined Git tree is `62b4bd1fd12ed3d6cda3a6c90bc4ac821ca2d698`. It includes the current chat actions and the Windows linked-worktree scenario. No integration commit was added to either branch.

The six named Windows tests passed on both sources. The combined backend selection passed 129 tests with eight platform skips. Strict Clippy passed on the workspace and all four desktop configurations. The combined Rust workspace passed 1,393 tests, followed by 68 opt-ins. All 92 desktop scenarios passed across the standard and supplemental runs. The [build record](evidence/windows-native/2026-12-18/builds.json) pins the host to its matching worker manifest.

On 18 December the checks covered manual folder replacement. That build lacked a native Windows installer or automatic updater. A Chromium diagnostic file invalidated a writable payload. Its [recovery instructions](evidence/windows-native/2026-12-18/README.md#return-to-a-verified-folder) explain how to preserve it and restore the previous verified folder.

## 16 December 2026 · Original baseline and Windows qualification through `c50ba9d7`

The Windows team tested [8ae702c2](https://github.com/Nocturn3529/VARIANT-1/commit/8ae702c2ce9b476907583cdd57c2934524b6b604) from [PR #31](https://github.com/Nocturn3529/VARIANT-1/pull/31) in a detached checkout. The Windows fixes are on [draft PR #32](https://github.com/Nocturn3529/VARIANT-1/pull/32). The branch tip of #31 advanced to `b5059e39` during qualification. The baseline results apply to the requested commit. All measurements below are local to Windows x64 on 16 December 2026.

## Decision recorded on 16 December

The 16 December decision was to defer the default change for review. The team exercised the Windows application, manual folder updates and recovery. A writable managed browser installation failed an integrity recheck in one run. A native Windows installer, release feed, automatic updater and automatic recovery from an interrupted update were missing from that build. The Electron installer and updater target the existing Electron product. Neither was used to simulate native coverage.

The tests used disposable profiles, synthetic data, local HTTP responders and loopback providers. The desktop and host launched explicitly. Existing installations, the user's clipboard, credentials and real chats were excluded. No release, default switch, retirement of the Python services or merge was performed.

[Backend totals and skipped reasons](evidence/windows-native/backend.json) · [Per-test outcomes](evidence/windows-native/follow-ups.json) · [Source launch and Stop checks](evidence/windows-native/additional-checks.json) · [Rust test results](evidence/windows-native/rust.json) · [Executable SHA-256 values](evidence/windows-native/executables.json) · [Graphical runs](evidence/windows-native/gui.json) · [Installation and rollback records](evidence/windows-native/handoff.json)

## Environment and repeatability

Windows 11 Home x64 build 26300, 12 logical processors, 16 GB RAM, RTX 3060, NTFS. The private toolchain used Rust 1.100.1 for `x86_64-pc-windows-msvc`, VC 14.44, Windows SDK 10.0.26100, CPython 3.13.15, PyInstaller 6.20.0, Node 24.16.0 and Git 2.54.0.windows.1. The Cargo checks used the lockfiles and the offline package cache. The source and packaged Python environments used their respective dependency locks.

The initial Playwright payload was hard-linked to the local dependency cache. The stager refused it with `managed_browser_unverified`. The lab checked all 109 recorded driver files against their wheel hashes and made independent copies without changing their bytes. Both trees were staged and reverified after moving them to a directory with spaces and a non-ASCII name. The optional payload includes Playwright 1.61.0, Chromium and headless shell revision 1228, ffmpeg 1011, winldd 1007 and the pinned Windows desktop driver. Use independent files when provisioning this payload.

### Baseline

| Check | Passed | Failed | Skipped or ignored |
|---|---:|---:|---:|
| Python, standard selectors | 5,507 | 4 | 2,061 |
| Python, expanded native selectors | 7,043 | 254 | 275 |
| Rust workspace | 1,326 | 57 | 78 |
| Rust opt-ins, including the relocated Chromium case | 56 | 11 | 11 subprocess helpers excluded |
| Desktop default | 705 | 2 | 0 |
| Desktop smoke | 716 | 2 | 0 |
| Desktop bundled | 683 | 2 | 0 |
| Desktop bundled and smoke | 694 | 2 | 0 |
| Graphical scenarios, source and relocated | 64 | 12 | 0 |

Totals are per invocation or selector set. The desktop configurations overlap. The Rust totals use each test binary's final result, excluding results emitted by subprocess fixtures. The opt-ins exercise the ignored cases with prerequisites installed. The 11 remaining ignored functions are entry points invoked by other tests. Workspace Clippy and all four desktop Clippy configurations passed with `--all-targets -- -D warnings` at the pin. The linker printed messages for generated import libraries. Cargo also reported its existing unused `tempfile` dependency in desktop-control.

The ordinary Python run collected 7,572 tests. Four fixture failures covered long-path Git setup, ConPTY control sequences in a variable probe, a Git review observation deadline, and a late-output timing assumption. All four passed after repair. Most ordinary skips depend on explicitly selecting the Windows host and libraries. The 46 Windows-only cases were reconstructed from 21 definitions and parametrization, including 20 worker cleanup attempts. All 45 eligible cases passed in the ordinary run. The remaining copy-destination case passed with the native host. The expanded baseline selected the Rust execution library. It passed 44 of those 46 and failed the two real ConPTY checks (raw Ctrl+C and real console handles). Both were repaired. No original per-test macOS skip list was available to compare against. A dedicated run of all 46 passed together on the repaired Windows host.

The expanded baseline collected the same 7,572 tests with the native executable, supervisor, FFI libraries, frozen worker and browser present. It took 6,089.36 seconds. The remaining 275 skips include Unix-only process tests, disposable Fernet tests on a Windows DPAPI system, link and ownership checks, Windows symlink privilege limits, macOS-only checks and optional components. [The backend ledger](evidence/windows-native/backend.json) lists each skip reason and exact test IDs for failures. Counts from the two runs must not be added.

### Results after the Windows changes

Run 54 used the intermediate `winrel2` binaries and fixtures collected earlier in development. It reported 7,240 passes, 63 failures and 275 skips. Its 63 failures included 60 from the expanded baseline plus an idle-output wait, a forced Stop and a first-use catalog check. The Windows changes continued during this run. The [per-test outcomes](evidence/windows-native/follow-ups.json) preserve the failures and the results from each subsequent selector set separately.

Run 109 used standard Python selectors at `8810bae0`. Run 117 used the `winrel4` host, supervisor, DLLs, browser and rebuilt worker at `0d2b749d`. Both collected 7,585 tests, 13 more than the pin. Every test ID from the pinned expanded run was present. All 7,043 original passes remained green, all 254 original failures passed and the same 275 tests skipped. All 13 additions passed. The four standard baseline failures and all 63 intermediate failures also passed in run 117. In total, 259 distinct test IDs failed at least once in the three earlier suites. Each passed in run 117 without a retry during that run. Its pytest time was 4,199.70 seconds and the full wrapper took 4,210.15 seconds. Both green runs emitted the Starlette test client’s existing `httpx` deprecation warning.

Two checks were run separately from those selector sets. The optional source phonemizer passed with `kokoro-onnx==0.5.0` in an isolated directory. The dedicated `VARIANT1_TEST_KERNEL_EXE` check originally asserted the legacy executable name after a working cell. The updated check compared the running frozen interpreter and PATH to the explicitly selected worker. It passed with three existing packaged-location tests. The original skip counts remain in the table.

| Check | Passed | Failed | Coverage |
|---|---:|---:|---|
| Python, standard selectors | 5,520 | 0 | 2,065 skipped, one dependency warning |
| Python, expanded native selectors | 7,310 | 0 | 275 skipped across 67 reasons, one dependency warning |
| Windows-only Python cases | 46 | 0 | All 46 selected together |
| Rust workspace | 1,389 | 0 | 79 ignored, strict Clippy passed |
| Opt-in Rust tests | 68 | 0 | All executable opt-ins, 11 subprocess entry points excluded |
| Windows workbench file checks | 26 | 0 | Subset of the workspace, also run separately |
| Desktop default | 708 | 0 | Strict Clippy passed |
| Desktop smoke | 719 | 0 | Strict Clippy passed |
| Desktop bundled | 686 | 0 | Strict Clippy passed |
| Desktop bundled and smoke | 697 | 0 | Strict Clippy passed |
| Final matched graphical run | 76 | 0 | 38 source, 38 relocated, 332 verified captures |
| Additional Git and attachment cases | 12 | 0 | Both layouts and both exit modes |
| Production desktop launches | 6 | 0 | Regular, trial and implicit first-use profiles |
| Two-way data transitions | 6 | 0 | Python, previous native host and previous staged package in each layout |
| Manual replacement checks | 14 per build | 0 | Exact prior commit and synthetic version change |

The final matching pair is `winrel4-gate-04` and `handoff-winrel4-01`. The independent combined verifier matched the production desktop, host, frozen worker, runtime, browser, previous app tree and previous host against separately recorded SHA-256 inputs. It checked all 332 graphical images, six production startup runs and six second-launch checks. The 12 supplemental scenarios added 72 images for **88 successful native scenarios and 404 captures**. The [graphical results](evidence/windows-native/gui.json) distinguish the earlier successful runs on the intermediate hosts from the final matched build. There were 36 forced-exit runs and 40 normal ones, including four comparisons. The supplemental runs exercised regular Git, linked worktrees and the attachment composer. Each Git scenario checked staged and unstaged changes, an unchanged CRLF control and byte preservation of the real index and working files. The Windows Save test verified consecutive saves and the external edit check preserved the unsaved draft. The production startup, handoff and installation rows use `winrel4`. Each startup checked second-instance forwarding, cross-mode refusal and the original owner, then confirmed cleanup of the desktop, host, console helper and connection record. The installed Electron preview.4 executable retained its original SHA-256.

The six handoffs pair the source tree and relocated folder with each of Python, the earlier native host and its complete earlier package. Each produced three turns, six messages and five rejected duplicate submissions. The two packaged rollback cases performed and verified an additional one-time action under the earlier worker.

The final workspace run was serial. The test log also contains nine successful subprocess fixture invocations. Their parent results are counted once. The four desktop configurations total 2,810 passing executions, with overlap between configurations. Root workspace formatting passed. A supplemental desktop formatting check still reports six pre-existing files under `rust/desktop/src/host/compare*` with this toolchain. They were kept outside the Windows changes.

### Two follow-ups to the full backend runs

The developer launcher runs a CPython check before it starts the desktop. Direct launches of the built executable do not exercise this step. `cargo native --check` failed on the pin, on `0d2b749d` and in a separate Windows source archive with only the 19 native-source dependencies installed. Rust passed the canonical backend path with the Windows extended-length prefix while CPython reported the same environment using an ordinary drive path. The old check compared their spellings and reported an unavailable worker. The repair compares directory identity. Both path forms passed and an otherwise loadable sibling worker directory with a different environment was rejected. A negative control that omitted the identity check accepted that sibling. The fixed probe passed `cargo native --check` from a source archive under a Unicode directory with just the 19 native-source packages. The first GUI harness expired during a Cargo rebuild before a window opened. A later launch succeeded but the rebuild had changed the host hash. A further run verified both binaries before startup, during use and after closure. With the actual `cargo native --profile-dir` command, the second launch returned to the same owner, a forced exit released the host, and the next launch shut down normally. All 28 tracked process identities from that run exited. These two developer launches are separate from the release matrix.

In run 54 an idle-output test timed out waiting for its marker and a Stop escalated to a hard restart after the test's one-second grace period. Those observations do not establish what delayed the worker. A separate controlled worker ignored interrupts and wrote a marker before forced retirement. This reproduced a reporting defect. Cleanup discarded the Stop origin before the receipt was formatted. Both direct Stop and Steer followed by Stop reported a generic host cancellation. The fix keeps the origin until the execution's own cleanup. With and without the Rust supervisor, the corrected checks passed all 33 selected cases per mode. They verified one marker, the correct origin, a new generation and an unchanged anonymous cancellation. The interrupt grace period stayed the same.

The two follow-ups are separate commits [aa8a23cd](https://github.com/Nocturn3529/VARIANT-1/commit/aa8a23cd884bd962cf59036e3606a7718e80e62b) and [1ff28d70](https://github.com/Nocturn3529/VARIANT-1/commit/1ff28d7063987f6e176f83dd3e0be6c6079afbc8). The full 7,585-test runs predate these commits. On the combined source, the same 33 tests passed again in each mode. The source-worker and dependency suites passed 29 tests, with one Unix symlink fixture skipped. All 16 Rust launcher tests and strict launcher Clippy passed. The actual PR checkout passed `cargo native --check` and the rebuilt release-mode developer launcher passed `--check` against the same source. The [additional evidence](evidence/windows-native/additional-checks.json) separates these checks from the full runs.

### Failures retained during qualification

- The first complete GUI attempts with the intermediate hosts succeeded. After a Windows connection-record read error stopped the next attempt, the final GUI rerun and independent verifier passed. The earlier evidence remains in the local lab.
- A reviewed edit initially succeeded in the filesystem but its Rust assertion expected the alternate Windows prefix. The Windows tests now compare the verified location and file bytes. Prepared changes retain the exact diff, approval digest, owner checks and no-replay assertions.
- A mutation worker cleanup test exposed an additional sharing violation. Retirement retries removal of its own checked scratch directory within the existing bounded cleanup window. It never repeats the cell. A separate abrupt browser test hit a temporary sharing violation **after** verifying process exit. An independent reproduction observed 36 process identities per run and no surviving process in all three runs, including the one cleanup failure. The fixture now allows two seconds for the Windows sharing violation to clear after the same process checks.
- A local-model transition hit a five-second fixture deadline in a concurrent workspace run. The identical executable passed the isolated case. Several intermediate model checks also expected verbatim-prefixed paths. The fixed native inventory returns ordinary, round-trip-verified Windows drive paths. The Python/Rust comparisons retain exact model IDs, selections, source metadata, projector associations and all non-path fields.
- The Windows Python adapter now uses UTF-8 even when started without the desktop. Adapter shutdown also handles a WebSocket already closing without issuing a second close frame. Real WebSocket tests and the affected profile handoffs passed.
- The ordinary Windows sample and speech tests use synthetic credentials. Current-user DPAPI does not rotate when a Unix-style key file is overwritten. The Windows test rotates a synthetic credential through a second authorized window and verifies that the stale approval is rejected. A fresh synthetic native profile initializes its storage before Python writes an unbound test credential.

### Windows findings

| Area | Observed result and change |
|---|---|
| Process ownership | A redirected venv launch included a real CPython process and a Windows console helper. The host now checks that helper's executable and direct parent. The execution library supplies explicit ConPTY standard handles, waits for the leader and empty Job on termination, and checks the actual members during cleanup. |
| Frozen CPython | A non-ASCII mutation request was decoded with code page 1250 even with UTF-8 environment variables. Binary JSON input preserves Unicode paths and helper arguments. The offline extension install failed when pip's bundled distlib could not load launcher resources from the frozen module archive. The Windows package now includes that module on disk and probes the installation entry point. |
| Durable storage | Windows blocked a second reader of a nonempty, exclusively locked marker with error 33. The copy and comparison commands now read from a verified duplicate of the held handle. They retain the lock. Tests also cover stale connection records, distinct checkpoint paths, SQLite URI conversion and transient WAL sidecar retirement. |
| File changes | Python records the full volume identity. The prior Rust receipt recorded only a shorter identifier and missed rollback of an interrupted Python change. The recovery test now restores the original CRLF bytes. A reviewed replacement also hit error 5 while its own read handle remained open. The guard stays through the final check and releases before publication. |
| Project and model paths | Git for Windows rejected verbatim drive paths passed to worktree commands. Only the Git arguments change spelling. Independent fixtures use legal NTFS filenames and exercise ordinary and linked repositories. The model path fixture recognizes the two equivalent Windows spellings. The portable simulator build inherits the linker search path. |
| Browser | The same saved value survived at a 210-character Chromium root and disappeared at 247 characters. A separate probe lost persistence with a verbatim path. New deep Windows managed profiles use a shorter directory keyed by the full digest of the chat and browser identity. Existing nested data is preserved. Chrome also created a diagnostic log beside the executable when its cache index directory reached 248 UTF-16 units. Windows now places new deep managed data at `data/browser/profiles/chromium/<identity digest>` and shortens only the fixed part of the randomized driver temporary name. A path that still cannot fit the cache directory and local-storage manifest fails before launching Chromium. That constraint remains relevant to unusually deep profiles. |
| Checkpoint review | The Python profile hash used an ordinary drive path. Native review used its extended spelling. The Python workspace path now has to resolve back to the identical directory before the compatibility comparison. Review remains explicit and a changed workspace is refused. |
| Windows Save | The first save could write correct bytes and still report failure when Windows normalized inherited access-control flags. The replacement check accounts for that normalization under the pinned parent while stale-version checks retain exact equality. The adjacent directory test now submits a literal traversal segment. |
| Input and tests | The harness isolates Windows system-data paths, supplies the Python launcher with UTF-8 settings, waits on an explicit late-output signal and measures the source worker's idle process count. Native tests distinguish the Windows Enter key from LF, preserve fixed byte expectations and use the requested frozen executable's identity. |

### Graphical evidence

The pinned rollout first stopped at checkpoint review after 14 passes. Independent runs completed the missing scenarios. The 12 failing cases consisted of four checkpoint review failures, four Save failures and four local-model path assertions. They covered source and relocated layouts with normal and abrupt exit variants. An abrupt case that failed before its exit step supplies no forced-termination evidence. The first attempt with the final host, gate 03, completed 55 scenarios, then Windows denied a fixture read of the new connection file. The idle outer test launcher had to be stopped after its children exited. The revised harness tolerates transient read errors only until its original readiness deadline. Gate 04 started from the beginning. All 959 observed process identities and five verifier processes from that run exited. The later desktop audit found no survivors among 5,281 process identities observed across the complete desktop effort, including the earlier interrupted run.

The example images below are original app-only captures from gate 04. The filenames and SHA-256 values are listed with that run in the graphical evidence. The four conflict captures from the source and relocated builds, before normal and forced exits, were byte-identical.

| Screen | What to inspect |
|---|---|
| [Relocated first launch](evidence/windows-native/get-started.png) | Local setup opens without an account. |
| [Source checkpoint](evidence/windows-native/checkpoint-result.png) | The historical turn shows the deliberate pre-approval refusal. The Python panel shows one restored value and zero skipped after review. |
| [Source file conflict](evidence/windows-native/conflict.png) | The editor retains the unsaved draft and reports an external change to a Unicode filename. |

The native file picker rejected a two-file batch after an external replacement. A fresh selection succeeded. Drafts remained chat-specific and both chips could be removed. The renderer handled image-paste events. Windows denied the attempt to create an isolated clipboard station and the shared clipboard was nonempty, so OS-level clipboard transfer and a physical Ctrl+V remain unverified. The tray icon registered and was disabled again. A second launch reactivated the minimized original window. An isolated Win32 probe obtained the tray icon rectangle from the shell and confirmed its removal. The real menu callback handled Show, Settings, Live Logs, Quit and dismissal with simulated menu choices. A physical Explorer tray click remains unverified.

### Boundary tests

- At Windows application data root lengths of 103, 107, 108 and 109 UTF-16 units, the final managed-browser boundary probe completed two visits per profile. Length 125 was rejected before a visit or creation of a Chromium Default profile. The 109-unit case put the Chromium folder at 205 and the cache index directory at 247. An isolated copy of the browser payload had 1,973 files before and after use, with identical hashes and no new log.
- A browser payload already used at an earlier failing depth could contain a newly written `debug.log`. A clean copy restored the original packaged tree digest. To repeat staging with a separate input, add `--managed-browser-from <absolute-clean-source-root>` to both the rollout and handoff commands alongside `--managed-browser`. Keep the runtime copy used for actual pages separate from the clean input.
- Per-test isolation matters for the Windows backend numbers. The expanded original ran with the normal pytest directory depth. Both expanded candidate runs used the runner's supported `--basetemp` under shorter disposable roots of equal length. The depth probes above use the same host with controlled directory lengths. Pass-rate changes across those two expanded runs alone cannot isolate the impact of a code change.

### Manual replacement and recovery

The candidate is a staged Windows folder with an external verification record and an independently hashed inspector. [The rehearsal](../scripts/tests/test-native-windows-install.py) creates a local ZIP from that folder. It checks the ZIP and tree separately and never installs to Program Files. The earlier executable is from [33bb6af5](https://github.com/Nocturn3529/VARIANT-1/commit/33bb6af5f76c13ba6b0acae080ffed314b78ccbf), the parent of the pin. Both commits identify themselves as `0.1.1-preview.4`. A second private fixture was built from that parent with the version fields changed to `0.1.1-preview.3.winlab.1`. The fixture distinguishes versions without claiming to reproduce a published native release.

The 14 checks cover initial integrity, a wrong archive digest, damage, truncation, an incomplete tree, a clean extraction, the wrong prior record, cancellation, an occupied destination, interruption between directory moves, replacement, preservation of the old folder, rollback and preservation of the candidate. A separate child exits deliberately after moving the old folder. The harness revalidates that folder before restoring it. This demonstrates operator recovery. The interruption leaves a gap in which the live path is absent.

The untouched pin reached the profile copy and returned `copy_staging_failed`. A later run uncovered the same lock limitation in the previous executable's copy verifier after rollback. The retained candidate inspector verifies the stopped profiles across the swap. The old binary independently verifies its own installation, reopens the trial copy, runs a cell and reopens it again. The prior verifier still has the limitation.

The final manual pair tested with `winrel4` passed with the true predecessor and with the synthetic version difference. Per run, the original profile and pre-rollback backup stayed unchanged, six messages survived, and five duplicate requests were rejected. Two settlements, two budget charges, two budget events, one tool admission and one outcome were verified. Five artifact objects and their five grants remained in scope. The candidate and the rolled-back worker each executed their intended one-time action exactly once. No additional call followed a duplicate.

### Remaining Windows limitations

- There is no native Windows setup executable or automatic updater in this revision. A verified ZIP folder swap does not exercise setup registration, signing, shortcuts, update notification, an update service, uninstallation or unattended recovery.
- A real Chromium download could exceed the normal click budget. The app returned `UNCONFIRMED` after a single click. A stock Playwright reproduction reported a Blob event at 63 ms but did not make the stream available until 6,527 ms. At the two controlled suite depths, a stalled transfer returned `UNCONFIRMED` around six seconds after one button event and one GET, with zero published files. A separate stress case returned early and is excluded from the timeout claim. The Windows transfer test now explicitly configures a 20-second click budget for that case, keeping the 1,240,123-byte comparison and ownership checks. The interrupted attempts were preserved. No change to the application timeout or effect-replay policy is part of this qualification.
- A verified writable installation changed after one relocated browser scenario. A fresh copy of the same tree subsequently passed the full opt-in suite with matching pre- and post-run hashes. Chromium wrote a 153-byte `debug.log` beside `chrome-headless-shell.exe` after a transient GPU command-buffer failure. The test reported a successful browser workflow, but the external inspector correctly returned `managed_browser_unverified` afterward. The affected installation and both verification records were retained. No hash exclusions were added. Use an immutable delivery layout or design a separately verified writable browser copy before approving portable updates.
- A separate disposable copy had a temporary NTFS deny-write rule on the application tree. A shell-directory write challenge was refused. Two browser runs and all pre/post verification checks passed. The helper's strict comparison of the restored security descriptor then failed on the automatic-inheritance flag. Follow-up checks found the original inherited access rules, no explicit or deny entries, write access restored and no change to the installation hash. This exercise used no existing installation or personal profile.
- The effective browser data root must leave room for the cache, local storage and private driver paths. A profile at 125 UTF-16 units failed closed in the recorded layout. Existing long profiles were not silently relocated.
- OS clipboard transfer, manual Explorer menu clicks, real model endpoints, live accounts, hardware microphone permissions and release signing remain outside the demonstrated coverage.

### Windows build identifiers

The [full manifest](evidence/windows-native/executables.json) records the four desktop variants, supervisor, DLLs, the lean and browser-enabled trees and the earlier reference builds. The verified installation in this test was built locally. No installer or production update was published.

| Component | SHA-256 |
|---|---|
| Original production host | `41f0d77052460735bde253ceddcfc4d8bfb4f5bbfad87deea7f008b3e129a691` |
| Rebuilt developer launcher (separate follow-up) | `24a1edf302ef63d72fe35e678d69f14af95ed94f488ed61574b4dbe5f0ca8493` |
| Repaired production host | `7946fb3111c93acaa978be689ae9d2dcb91f0822140173f4af8f4c34ad465609` |
| Repaired bundled desktop | `b025b43cff40b00889d23d3eb5b40b59aeffafcd2a19e8a066c5249a634e1376` |
| Repaired frozen worker | `346429148cdcb5579f9735475c410f08d0330cd5f0f915cbc21bdae3b9d790a9` |
| Repaired worker contract | `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13` |
| Lean Windows application tree | `453a19e9a8eb082bf08aebb1c86b14c2fcef92765acd703f0b8183d42aa3aa63` |
| Windows tree with browser and desktop driver | `03260d7215666f43389b3aee800b0c1f9b3f8deb3b3f88e27fce5ce41e7a43b7` |
| Verified prior native tree | `19b1aa0f8d6ea314d2f6014f5edab7766758d279416e620637e087aaee777e3a` |
| Final graphical report | `ded166c9c05086825b5651d98d1319cd7f9f77e744935dbbaed846d0318d4809` |
| Matching production handoff | `defd57db1a753679e16245465432fc1270d3eb203d02e9947aa22833c93c1051` |

The final release host is from the Windows branch through `0bc85cd6`. The four unchanged desktop binaries were retained from `winrel2` for the matched `winrel4` bundle. A source-adapter shutdown fix and fixture corrections followed. The source-launcher probe and the Python lease are outside the frozen worker’s input manifest. The `variant1-native-dev.exe` in the original `winrel4` build inventory predates the source-launcher fix. It is a developer tool and is absent from the staged application. [Additional checks](evidence/windows-native/additional-checks.json) identify the separately rebuilt launcher. The original and earlier tree digests are pre-use measurements. The installed Electron preview.4 binary remained at SHA-256 `d783727982a9fad9a69f04ed4a8940623ab425398b53e95b96af9523f0ecc60b`.

### Reproduction notes

Use these paths and environment variables with the historical Windows build.
For the current layout, see [validation](VALIDATION.md) and [the MSI build](#build-a-windows-x64-msi).

The final Rust pass used one test thread to reduce competing native launches. Start from the [host](NATIVE_HOST.md), [worker](NATIVE_WORKER.md), [desktop](NATIVE_DESKTOP.md), [setup](SETUP.md) and [migration](NATIVE_MIGRATION.md) guides. Use a new Windows x64 checkout, empty local data roots and synthetic services. Record the hashes from each independent build before invoking the verifier. Select the packaged worker only for the cases that require it.

```powershell
$env:RUST_TEST_THREADS = '1'
cargo native --check
cargo build --release --locked --offline --workspace
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace --no-fail-fast
cargo test --locked --offline -p variant1-workbench-files
foreach ($features in @('default','smoke','bundled','bundled,smoke')) {
    $flags = @('--locked','--offline','--manifest-path','rust/desktop/Cargo.toml')
    if ($features -ne 'default') { $flags += @('--features',$features) }
    cargo build --release @flags
    cargo clippy @flags --all-targets -- -D warnings
    cargo test @flags --no-fail-fast
}
node scripts/test-python.js
```

For the additional Rust cases, point `VARIANT1_TEST_PLAYWRIGHT_ROOT` at the checkout, `VARIANT1_TEST_PLAYWRIGHT_APP` at the verified moved browser bundle, `VARIANT1_TEST_PYTHON` at the pinned environment's interpreter and `VARIANT1_RUST_TEST_WORKER` at the corresponding frozen worker. Select the ordinary native backend services with the environment described in the host guide. Use a separate, short disposable pytest temporary root for deep Windows test names and record the path length. Run 117 used the following PowerShell selectors. Set `$bin`, `$worker`, `$browsers` and `$freshTestRoot` to the absolute build directory, frozen worker executable, Playwright browser cache and an unused temporary directory. Use a separate shell from the standard Python run.

```powershell
$env:VARIANT1_RUST_HOST = Join-Path $bin 'variant1-host.exe'
$env:VARIANT1_RUST_KERNEL_SUPERVISOR = Join-Path $bin 'variant1-kernel-supervisor.exe'
$env:VARIANT1_RUST_HOST_SERVICES = Join-Path $bin 'variant1_host_services.dll'
$env:VARIANT1_RUST_EXECUTION_HOSTS = Join-Path $bin 'variant1_execution_hosts.dll'
$env:VARIANT1_RUST_MODEL_STREAM = Join-Path $bin 'variant1_host.dll'
$env:VARIANT1_RUST_TEST_WORKER = $worker
$env:VARIANT1_RUST_TEST_BROWSER = '1'
$env:VARIANT1_BROWSER_NATIVE_TEST = '1'
$env:PLAYWRIGHT_BROWSERS_PATH = $browsers
$env:VARIANT1_BROWSER_TEST_CHROME = Join-Path $browsers 'chromium-1228/chrome-win64/chrome.exe'
$env:VARIANT1_TEST_CHROME_EXE = $env:VARIANT1_BROWSER_TEST_CHROME
node scripts/test-python.js tests "--basetemp=$freshTestRoot" -p no:cacheprovider -vv -rs --tb=short --durations=30 -o faulthandler_timeout=300 --color=no
```

Use a fresh shell for the Rust opt-ins and set the four Rust test paths described above.

```powershell
cargo test --locked --offline --workspace --no-fail-fast -- --ignored --skip child_fixture --skip verify_environment --skip fixture_recipe --skip pipe_fixture --skip coding_fixture_check_process --skip command_fixture --skip storage_fixture --skip ws_fixture
backend/.venv/Scripts/python.exe -IB scripts/test-native-windows-install.py --help
```

Run the installation helper with the two absolute application paths, their external records, the two independent host paths, trusted host and tree digests, an unused output path, and `--with-handoff`. Keep the old and new folders outside both profiles. For the graphical run enable `--settings --managed-browser --project-files --compare-profiles --verify-artifacts`. Include the production startup, first-launch, second-launch and previous-package arguments on the handoff, then cross-check both independently recorded digests using [the rollout verifier](host/rollout.md#check-saved-desktop-results).
