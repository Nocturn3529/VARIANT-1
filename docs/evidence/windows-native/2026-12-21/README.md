# Windows x64 delivery · 21 December 2026

Windows Installer installed the Rust desktop, Rust host and frozen CPython 3.13.15 worker as one per-user package. The machine was Windows 11 x64 build 26300 with the MSVC toolchain and Node 24.16.0. All provider traffic used synthetic fixtures. The packaged application retained version `0.1.1-preview.4`. The checkout's Rust default and the explicit Electron path are unchanged by this work.

| Input | Git SHA |
| --- | --- |
| PR #31 starting point | `535851ba5c2eacddec483b969654c658daeb5187` |
| Compiled runtime and test sources | `f46bc0620b28ff34f0b6849fef82fcdeb04f3d24` |
| Compiled source tree | `ee2e5423126e0a0115692ec7a9ff20503205f51c` |
| MSI builder and qualification harness | `d0fef170f8c35e5d1db966867cc24e795c09717f` |

[Build identities](builds.json) pin the production, smoke and default desktops, runtime libraries, verifier, worker manifest, WiX tools and test packages. The host SHA-256 was `0726769c8b41bcc2706d9c9089735285bc7e95a06a3b94b848214d16f70e8fc3`. The matching worker contract was `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13`.

## Installer

[Build and maintenance commands](../../WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi) apply to this layout. The **unsigned** local MSI was 516,574,701 bytes, SHA-256 `4c8e915f52278781577b9ac2813aeabb0e529493fb420b216d0579e963b2fab8`. I unpacked it with WiX Dark and reconstructed all 1,986 files from the MSI directories and file identifiers. The independent host accepted the complete extracted tree and the separate record. The embedded verifier matched that host byte for byte. The QA MSI and the ordinary-name MSI had identical installation sequencing and shortcut targets in their MSI tables. The shared payload digest was `6ad3e44275c3b0a618251cc0f0a602006d219d792c94dbe006ccd55c7019d2e3`.

The real installations used a distinct per-user test family with unique registry, directory and shortcut names. The ordinary-name MSI was never registered on this workstation. The earlier package used a retained synthetic `0.1.1-preview.3.winlab.1` build and its matching worker. No release, signing or automatic update channel was involved. WiX issued language metadata warnings for third-party binaries. Validation excluded only ICE91, which concerns per-machine installations into user folders.

The [Windows Installer observations](installer.json) include the MSI return codes, file digests, [installed desktop](installed.jpeg), shortcut results and process checks. The installed tree passed the independent verifier after upgrade, repair, browser use and startup.

| Operation | Observation |
| --- | --- |
| Install 0.1.103 in an empty location | Per-user registration and both shortcut targets matched the older stage. |
| Cancel before and during transfer | Both returned 1602. The old product stayed installed and verified. |
| Unexpected file during upgrade | The embedded verifier rejected it. Windows returned 1603 and preserved the foreign file and older product. |
| Upgrade to 0.1.104 | Old registration and version directory removed. The new version and complete hash matched. |
| Try 0.1.103 over 0.1.104 | Windows returned 1603. The newer installation remained intact. |
| Remove the worker manifest and repair | `/faums` restored the exact manifest and payload. |
| Activate the actual Desktop and Start Menu links | Each link opened the app in a separate trial. The other link then forwarded to the existing owner. All four `ShellExecuteExW` activations succeeded. |
| Uninstall and return to 0.1.103 | Registration, links, test app key and directory cleared. Reinstalling the earlier MSI restored its original hash. |
| Clean 0.1.104 install | Six starts across regular, trial and default profiles passed. Both graceful and abrupt termination with restart were covered. The second launch retained the same owner. |
| Final uninstall | Both product IDs were absent. No test-family directories, shortcuts or application registry entries remained. |

The earlier shortcut harness expected the venv shim PID instead of the Python child that invoked the shell. The two recorded trials used a direct interpreter, matched the launched handles to the installed images and found no surviving test processes. These checks did not click icons in Explorer or exercise the interactive setup wizard.

The first rehearsal paused for the actual shell and browser checks. After uninstall, the committed harness ran again using `--startup` without a pause. It reproduced all 12 MSI return codes and all 13 comparable checks, including six clean-install launches. Both final product codes returned Windows Installer state −1 after removal. Both runs used the same verified test packages.

### Earlier attempts and the fix

The first two experimental packages removed the older product at the start of the installation transaction. Losing an external multi-package transaction owner and interrupting a single-package upgrade each left an old Windows Installer registration marked advertised. A restored file hash alone missed this. Windows SecureRepair required local approval to clear the stale advertisements. The preliminary files and links were removed from the test locations and retained separately. No Windows Installer policy or installer database was edited.

The final recipe gives each version its own directory and components. It schedules `InstallFiles` at 4000, the embedded verifier at 4001, `InstallExecute` at 6500, `RemoveExistingProducts` at 6501 and `InstallFinalize` at 6600. The prior files remain available during verification. A callback returned Windows Installer's `IDCANCEL` at first progress, then in a separate run after the new installation record was observable. A third run left an unexpected file in the candidate tree. The verifier rejected it. Each rejection retained the previous installed state, working links and complete tree. The controlled interruption does not simulate loss of power, a terminated Windows Installer service or a crash after previous-product removal.

## Regression results

| Area | Result |
| --- | --- |
| Rust workspace | 1,396 passed. Of 81 ignored entries, 70 opt-ins passed and 11 were subprocess entry points. |
| Rust desktop | 736 default, 714 bundled, 747 smoke, 725 bundled + smoke passed. No skips. Counts overlap between builds. |
| Clippy | Workspace and all four desktop configurations passed `--all-targets -- -D warnings`. |
| Backend and frozen worker | 148 distinct passes, nine platform skips, no failures. Includes all six Windows cases named in the previous review. |
| Desktop automation | 76 standard, 16 supplemental and four disabled-driver cases passed. 440 captures, no skips. |
| Launch and packaging | Node launch selection passed. Eight setup, 13 rollout and six offline packaging tests passed. |
| Handoff | Six production launches, six second-launch checks and six source/relocated handoffs passed. Each handoff rejected five duplicates and executed one cell. |

[Rust counts](rust.json) exclude nested test harness output. [Backend selectors, JUnit hashes and skip reasons](backend.json) describe the targeted suites. The explicit browser selector enabled one originally skipped stage case. This run did not repeat the full legacy Python suite. The [handoff results](handoff.json) pair the independently rehashed GUI captures with the production desktop, preceding native host and preceding package. The synthetic profile checks created no automatic migration path.

### Desktop observations

Worker-only setup, `npm start` and `npm run dev` passed with separate writable homes. Each stable native launch reused its owner on second invocation, exited gracefully, restarted and exited again. An earlier attempt rebuilt a host while that same executable was open. Windows returned error 5. A new invocation after source freeze passed. Close an active source build before rebuilding it.

The explicit `npm start -- --electron` fallback ran twice from a full archive at `535851ba`, before syncing the Rust browser change. The Electron and Python launch code is unchanged in the candidate. The recorded service was the full venv's `backend/server.py` without Rust selectors. Both exits removed the runtime records.

[Desktop observations](desktop.json) include the Chat Actions, Git, linked worktree and attachment scenarios in both layouts and exit modes. Git for Windows 2.54.0 used the system-wide `mingw64/bin/git.exe` layout. Portable and per-user Git layouts were not tested. With `*.md text eol=crlf` the normal and [linked](linked-working.jpeg) checkouts were clean, then both staged and working views correctly counted one addition and one removal. With only `core.autocrlf=true`, the [working view](config-only-working.jpeg) included an unchanged line and counted two additions and removals. The private Review index omits that repository setting. The originals, file identities and indexes were unchanged.

The real file picker rejected a stale selection after a same-size replacement. [Selecting both files again](picker-fresh.jpeg) cleared the warning and kept the chips isolated to the correct chat. A renderer image-paste event passed. Windows denied creation of a private clipboard station, so the shared clipboard stayed untouched. The driver-disabled scenarios tested status and declines. The four checkpoint captures showed an idle restored worker and a different live count in the inventory panel. The worker identity and restoration passed. The tests do not establish how long the inconsistent count lasts.

### Browser integrity

On installed Windows managed and personal sessions with no explicit executable override, the runtime copies the selected Chromium executable directory to fresh profile scratch space. It checks the entries and file contents against the original before starting the driver and keeps the scratch directory through process teardown. Explicit executables and remote routes keep their previous behavior. The full installation verifier still rejects unexpected files, including `debug.log`.

The old launch path rejected a staged installation after a diagnostic was written beside the active browser. With the fix, the same write affected only the private directory. A real 153-byte GPU diagnostic was also observed in a disposable developer browser tree. Keep developer browser and clean staging inputs separate.

[Installed browser results](browser.json) cover both the actual MSI host with frozen worker and a separate runtime check. The four inspection outputs were byte-identical. All seven observed private paths were removed and all 61 observed processes exited. At profile length 109 UTF-16 units, a synthetic HTTP attachment delayed the final bytes for seven seconds. The default budget recorded `unknown_effect` after 6,040 ms. A separate 20-second budget delivered the exact 131,072 bytes in 7,287 ms. Each request produced one click and one GET. The runtime did not replay an uncertain action.

Allow space for the additional executable directory per active installed session, approximately 269 MiB headless or 415 MiB headed for this payload. A hard process kill can leave temporary data. The deep source-only configuration at 109 units still cancelled both transfers early with a long driver TEMP path. At 65 units the source tests passed. An independent Playwright control reproduced the TEMP sensitivity. Use a short disposable root for source checks.

## Repeat the checks

Use the [build guide](../../WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi) for the frozen worker, bundled desktop and MSI. In a separate disposable checkout at the same source, prepare the [full environment](../../SETUP.md) with the pinned browser. Use short paths. For graphical launches set a new private `USERPROFILE`, `HOME`, `APPDATA`, `LOCALAPPDATA` and temporary folder for the application process and select an explicit test profile. Run Windows Installer itself in the intended test account with the unique QA family. Keep the clean staging input separate from the browser used by source tests.

From the worker-only checkout, run `npm start -- --profile-dir <new-absolute-path>` twice while the first window is open. Quit the first window, check its host exited and restart with the same arguments. Repeat with `npm run dev -- --profile-dir <another-new-path>`. For the fallback use the full checkout and isolated home, clear the Rust selectors, set `VARIANT1_E2E_SMOKE=1` and `VARIANT1_E2E_DATA_DIR` to a new absolute directory, then run `npm start -- --electron --user-data-dir=<new-chromium-folder>`. Quit and restart once. The smoke flag enables close-to-quit.

### Rust and worker suites

Use the workspace root in the full checkout. Fetch the two locked Cargo workspaces first. These commands assume the build guide variables and the frozen worker in `$work\worker\bin`. The desktop output names match the tests below.

```powershell
$env:RUST_TEST_THREADS = '1'
$worker = "$work\worker\bin\variant1-worker.exe"
$desktop = "$work\desktop\release\variant1-desktop.exe"
$fullPython = (Resolve-Path backend/.venv/Scripts/python.exe).Path
cargo clippy --workspace --locked --offline --all-targets -- -D warnings
cargo test --workspace --locked --offline --no-fail-fast
foreach ($features in 'default','smoke','bundled','bundled,smoke') {
    $flags = @('--locked','--offline','--manifest-path','rust/desktop/Cargo.toml')
    if ($features -ne 'default') { $flags += @('--features',$features) }
    cargo clippy @flags --all-targets -- -D warnings
    cargo test @flags --no-fail-fast
    cargo build --release @flags --target-dir "$work\$features"
}
$env:VARIANT1_TEST_PLAYWRIGHT_ROOT = (Get-Location).Path
$env:VARIANT1_TEST_PLAYWRIGHT_APP = $app
$env:VARIANT1_TEST_PYTHON = $fullPython
$env:VARIANT1_RUST_TEST_WORKER = $worker
cargo test --workspace --locked --offline --no-fail-fast -- --ignored `
  --skip child_fixture --skip verify_environment --skip fixture_recipe --skip pipe_fixture `
  --skip coding_fixture_check_process --skip command_fixture --skip storage_fixture --skip ws_fixture
& $verifier --verify-installation $app --record $record
```

Use a fresh shell for the backend. Each [backend group](backend.json) lists its exact test arguments and environment selectors. Set only those selectors for that group. For the installed-browser selector use `1`. For the supervisor use the sibling executable from the host build. For the two frozen worker selectors use the exact worker above.

```powershell
$pins = @{
  VARIANT1_RUST_HOST = $verifier
  VARIANT1_RUST_KERNEL_SUPERVISOR = "$work\host\release\variant1-kernel-supervisor.exe"
  VARIANT1_RUST_TEST_WORKER = $worker
  VARIANT1_TEST_KERNEL_EXE = $worker
  VARIANT1_RUST_TEST_BROWSER = '1'
}
$matrix = Get-Content docs/windows-native/2026-12-21/backend.json -Raw | ConvertFrom-Json
foreach ($row in $matrix.groups) {
    foreach ($key in $pins.Keys) {
        $value = if ($row.selectors -contains $key) { $pins[$key] } else { $null }
        [Environment]::SetEnvironmentVariable($key, $value, 'Process')
    }
    $cases = $row.tests
    node scripts/test-python.js @cases -p no:cacheprovider -rs --tb=short
    if ($LASTEXITCODE) { throw $row.name }
}
```

### Graphical tests

Use a fresh shell and no live provider credentials. For the gate use development and bundled smoke binaries. For production startup use the bundled binary without smoke features. Run the [handoff and paired verifier](../../NATIVE_HOST.md#check-saved-desktop-results) with the exact previous package and external host identities in [handoff.json](handoff.json). The current and previous directories must be independent copies.

```powershell
node scripts/test-start-desktop.js
node --test scripts/setup-python.test.js scripts/test-native-rollout.test.js
node scripts/test-native-rollout.js --source "$work\smoke\release\variant1-desktop.exe" `
  --bundled "$work\bundled,smoke\release\variant1-desktop.exe" --host $verifier --worker $worker `
  --out "$work\rollout" --settings --managed-browser --managed-browser-from C:\v1-clean-browser `
  --project-files --compare-profiles --verify-artifacts
& $fullPython -IB scripts/test-native-handoff.py --host $verifier --worker $worker --bundled $desktop `
  --out "$work\handoff.json" --production-startup --first-launch --second-launch --managed-browser `
  --managed-browser-from C:\v1-clean-browser --previous-host $previousHost `
  --previous-host-sha256 $previousHostHash --previous-app $previousApp `
  --previous-record $previousRecord --previous-tree-sha256 $previousTreeHash
```

For each supplemental case set `VARIANT1_NATIVE_BINARY` to the source smoke desktop and `VARIANT1_RUST_HOST` to the release host, with `VARIANT1_RUST_HOST_MODE=native`. Run `node scripts/test-rust-desktop.js --relaunch --captures <new-folder>` with one of `--changes`, `--changes --linked-worktree`, `--attachments` or `--chat-actions`. Repeat with `--abrupt`. For the moved layout, clear both host selectors, point `VARIANT1_NATIVE_BINARY` to a separately staged bundled smoke desktop and pass `--bundled`. Run `--desktop-status` and `--desktop-review` in each layout with the driver disabled and normal exit only.
