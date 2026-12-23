# Linux x64 native qualification

The dated sections describe the builds tested at the named commits. Their
commands use the paths and launch options available at the time. See the
[original records](evidence/README.md) for the captures. For this checkout,
use [source setup](SETUP.md) and the [Rust release process](RELEASING.md).

Use the verified `native-linux` artifact for the upgrade from preview.4 to
preview.5. Check the download before restoring executable permissions on
working copies of the AppImage and `linux-verifier`. Keep the results separate
from the earlier runs below.

**Native AppImage delivery (21 December 2026):** [21 December 2026 delivery](evidence/linux-native/2026-12-21/README.md) · [Builds](evidence/linux-native/2026-12-21/builds.json) · [Installer lifecycle](evidence/linux-native/2026-12-21/lifecycle.json) · [Desktop](evidence/linux-native/2026-12-21/desktop.json) · [Rollout](evidence/linux-native/2026-12-21/rollout.json) · [Supplemental](evidence/linux-native/2026-12-21/supplemental.json) · [Rust](evidence/linux-native/2026-12-21/rust.json) · [Backend](evidence/linux-native/2026-12-21/backend.json)

**Follow-up (18 December 2026):** [18 December 2026 follow-up & private `#31 + #32 + #33` integration](evidence/linux-native/2026-12-18/README.md) · [Builds](evidence/linux-native/2026-12-18/builds.json) · [Rust](evidence/linux-native/2026-12-18/rust.json) · [Backend](evidence/linux-native/2026-12-18/backend.json) · [Desktop](evidence/linux-native/2026-12-18/desktop.json) · [Handoffs](evidence/linux-native/2026-12-18/handoff.json)

The [21 December 2026 delivery](evidence/linux-native/2026-12-21/README.md) targets branch `codex/linux-native-delivery` at commit `d5b0489428c02e1817e4cdf28fa4c25ccb8453b8` (tree `8ab3f2a1cd7c93b7e1f7f557a13cd52982612cd8`), based on PR #31 commit [535851ba](https://github.com/Nocturn3529/VARIANT-1/commit/535851ba5c2eacddec483b969654c658daeb5187) where `npm start` and `npm run dev` launch Rust by default and `--electron` remains the explicit fallback. It adds pure-Rust Linux StatusNotifierItem/dbusmenu tray support, a verified AppImage packager, and a user-space XDG installer with upgrade, rollback, recovery and uninstall, then verifies them on the browser-enabled package with disposable profiles. Exact commands, build identities, results and remaining gaps are in the [delivery report](evidence/linux-native/2026-12-21/README.md).

The Linux team tested [c50ba9d7](https://github.com/Nocturn3529/VARIANT-1/commit/c50ba9d7bc286bca8d51e05e6ad8a040398abc52) (tip of [PR #32](https://github.com/Nocturn3529/VARIANT-1/pull/32), descended from [PR #31](https://github.com/Nocturn3529/VARIANT-1/pull/31) commit [8ae702c2](https://github.com/Nocturn3529/VARIANT-1/commit/8ae702c2ce9b476907583cdd57c2934524b6b604)) on branch `antigravity/linux-verification` (for draft PR #33), then completed the [18 December 2026 follow-up](evidence/linux-native/2026-12-18/README.md) stacked on updated PR #32 ([b69c3262](https://github.com/Nocturn3529/VARIANT-1/commit/b69c3262da4af845138afd08e2ce5ef36729a62b)) and privately combined with PR #31 ([e7f3bcfe](https://github.com/Nocturn3529/VARIANT-1/commit/e7f3bcfef73ddce258bed2372abfa50e30808dab), tree `b6aa4d4c656ae5e7e14563ae0faeaba1d656d87a`). The baseline results below apply to the untouched checkout at `c50ba9d7`. All measurements are local to Linux x86_64 on 16–18 December 2026.

## Decision recorded on 21 December 2026

The team recommended keeping the `codex/linux-native-delivery` branch as a draft targeting `codex/pr31-rust-migration` until the remaining release gaps were closed. On the 21 December 2026 branch, the Rust default launcher, worker-only setup, native AppImage packaging for the Rust desktop/host and frozen CPython worker, user-space install/upgrade/rollback/recovery/uninstall lifecycle, `.desktop` entry, icons, launcher symlink, live Linux system tray, Wayland and XWayland launches, managed Chromium, project files, attachments and regression suites all passed. Publisher signing, a release feed, automatic updater, unattended interrupted-update recovery, CI/release packaging for the native AppImage, and native Linux desktop-control action sessions remained open. This build retained the explicit Electron fallback (`npm start -- --electron`). The [current launcher](NATIVE_MIGRATION.md) rejects it. At that time, Electron packaging (`package.json` `build.linux` and CI `linux-package` / `linux-qualify`) built only Electron plus frozen Python `Variant1Backend`. No release or merge was performed.

The earlier 18 December baseline kept `npm start` → Electron because native packaging, desktop integration, tray and update delivery were then missing; it remains below as historical Linux qualification evidence.

All tests used disposable profiles, synthetic data, local HTTP responders, and loopback providers. The desktop and host launched explicitly. Existing installations, personal profiles (`~/.config/VARIANT-1`, `~/.local/share/VARIANT-1`, `~/.local/share/variant1-native`), the user's Hyprland clipboard, credentials, and real chats were excluded. No release, default switch, retirement of the Python services, or merge was performed.

[Backend totals and skipped reasons](evidence/linux-native/backend.json) · [Per-test outcomes and targeted runs](evidence/linux-native/follow-ups.json) · [Environment, Git, clipboard and standalone checks](evidence/linux-native/additional-checks.json) · [Rust test results](evidence/linux-native/rust.json) · [Executable SHA-256 values](evidence/linux-native/executables.json) · [Graphical runs](evidence/linux-native/gui.json) · [Installation and rollback records](evidence/linux-native/handoff.json)

## Native AppImage, installer, and tray delivery (21 December 2026)

Full details, reproducible commands, evidence index and screenshots: [21 December 2026 delivery report](evidence/linux-native/2026-12-21/README.md) · [Builds](evidence/linux-native/2026-12-21/builds.json) · [Installer lifecycle](evidence/linux-native/2026-12-21/lifecycle.json) · [Desktop](evidence/linux-native/2026-12-21/desktop.json) · [Rollout](evidence/linux-native/2026-12-21/rollout.json) · [Supplemental](evidence/linux-native/2026-12-21/supplemental.json) · [Rust](evidence/linux-native/2026-12-21/rust.json) · [Backend](evidence/linux-native/2026-12-21/backend.json).

Source: branch `codex/linux-native-delivery`, code commit `d5b0489428c02e1817e4cdf28fa4c25ccb8453b8` (tree `8ab3f2a1cd7c93b7e1f7f557a13cd52982612cd8`), one commit on PR #31 `535851ba5c2eacddec483b969654c658daeb5187`. The code adds pure-Rust Linux `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` tray support (zbus, embedded 32/64 ARGB32 pixmaps, empty `IconName` so hosts use `IconPixmap`), [`scripts/package-linux-appimage.py`](../packaging/linux/package-linux-appimage.py) (verified AppImage packaging), [`scripts/install-linux-native.py`](../packaging/linux/install-linux-native.py) (user-space install/upgrade/rollback/recover/uninstall with `.desktop`, hicolor icons and launcher symlink), and 17 focused unit tests.

| Check on the browser-enabled AppImage | Result |
|---|---|
| Rust format + workspace strict Clippy | PASS, 0 warnings |
| Rust workspace tests | **1,480 passed, 0 failed, 79 ignored** |
| Rust desktop `default` / `smoke` / `bundled` / `bundled,smoke` | **768 / 779 / 729 / 740 passed, 0 failed**; strict Clippy 0 warnings in all four |
| Rust `variant1-workbench-files`; opt-ins | **23/0** on `btrfs` and `tmpfs`; `packaged_worker` **4/0**, `browser_legacy` **1/0**, `browser_shutdown` **1/0**; browser payload unchanged |
| AppImage build (v2 `0.1.1-preview.4`, v1 synth `0.1.1-preview.3.linuxlab.1`) | 478,255,608 B / 181,234,168 B; round-trip extraction + `variant1-host --verify-installation` PASS |
| Installer lifecycle | PASS: install cancels ×3, install v1, upgrade cancels ×3, `upgrade_after_backup` and `upgrade_after_replace` crash + recover, clean upgrade v2, `rollback_after_aside` crash + recover, re-upgrade + clean rollback, final upgrade v2, Wayland FUSE + X11 launches, uninstall preserving profile/unrelated markers |
| Live GUI (final AppImage) | **86/86 PASS** (tray 56/56 + launches 30/30), tray icon fix verified (0 magenta placeholder pixels) |
| Full 76-scenario rollout (`--settings --managed-browser --project-files --compare-profiles --verify-artifacts`) | **76/76 runs, 332 verified PNG captures** |
| Supplemental `--attachments` + `--changes` (source/moved × quit/abrupt) | **8/8 runs, 40 PNG captures** |
| Isolated pure-Wayland clipboard + file chooser | **23/23 PASS**: text paste, PNG paste, `+` popup, chooser modal, real pointer selection of two files, 3→2→1→0 chip removal |
| Default launches, worker-only setup, Electron fallback | `npm start -- --check` / `npm run dev -- --check` rc 0; clean-checkout worker-only setup rc 0; Rust default launch + second launch + SIGINT rc 0; `npm start -- --electron` window + Python backend + close exit rc 0 |
| Python unit tests / delivery + browser tests | **17 passed** / **35 passed, 1 skipped** (darwin-only); pure CI subset 12 passed, 7 skipped |
| CPython compatibility | source `.venv` 3.13.18; frozen worker 3.13.15 manifest/contract/readiness match; `pip check`, 86-pin lock, `data.v1` PASS |

Key build identities: desktop `bundled` `bc1fba50c01717b7dc923a50d14c9284f7565b7a3b8835f92338431271efaba7`, desktop `smoke` `f79177f7eaa1061a0f01ee1d36f81d27aa8506bd41fb97dffefa5c453a54f295`, desktop `bundled,smoke` `35a25c5693dcd600b8166fba021215ac29d77670248c8dace3e75e8918822230`, host `68bc9fd4c9c9a910b0a9a4c3741cca00426017f8d92bb3603273e5910c19b3be`, frozen worker `958610cac726e392ca88b6689551be273d476b459914fbdeee84aa9232de07cf`, contract `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13`, managed browser `e96349d278aeebd44f8e3c2ad791106d598998ef8da7661df943ae35ffc485e9`, staged browser tree `94241847d7ff4f013ed0f2146a793647f6558fd348db9b81ad4168f045316bca`, **AppImage v2** `VARIANT-1-native-0.1.1-preview.4-x86_64-94241847d7ff4f01.AppImage` sha256 `d49ba73889f5ed16af77487a07608d8b6380de6255900f0dc7f16de57a822a60`.

The [delivery report](evidence/linux-native/2026-12-21/README.md) preserves the exact commands
for the December build. The outline below uses current paths for the
[packager](../packaging/linux/package-linux-appimage.py), [installer](../packaging/linux/install-linux-native.py)
and [desktop tests](host/rollout.md). Substitute the indicated paths and keep
the three desktop binaries separate. The two live GUI scripts belonged to the test lab.

```sh
export TMPDIR=<lab-tmp> TMP=<lab-tmp> TEMP=<lab-tmp>
export PATH="$HOME/.cargo/bin:$PATH" RUSTC="$HOME/.cargo/bin/rustc"
export CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=1

# Build, stage (optional flags after --out), verify and package
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features bundled --target-dir <bundled-target>
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features smoke --target-dir <smoke-target>
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features bundled,smoke --target-dir <bundled-smoke-target>
cargo build --release --locked --offline --bin variant1-host
variant1-host --stage-installation --desktop <desktop> --worker <worker> --out <staged> \
  --managed-browser-from <repo> --desktop-driver-from <repo>/bin/cua-driver > <staged>.json
variant1-host --verify-installation <staged> --record <staged>.json
worker/.venv/bin/python -IB packaging/linux/package-linux-appimage.py \
  --staged-app <staged> --record <staged>.json --host <host> --host-sha256 <sha> \
  --tree-sha256 <sha> --appimagetool <lab>/tools/appimagetool-x86_64.AppImage --out-dir <out>

# Native installer lifecycle (raw AppImage uses --trial-profile, not --profile-dir)
worker/.venv/bin/python -IB packaging/linux/install-linux-native.py install|upgrade|rollback|recover|uninstall|status ...

# Live GUI, tray, clipboard/picker, rollout and supplemental checks
#   live-gui-verify-final.sh all      -> 86/86 on the final installed AppImage
#   clipboard-picker-verify.sh        -> 23/23 in private headless Sway
node scripts/tests/test-native-rollout.js --source <smoke> --bundled <bundled,smoke> \
  --host <host> --worker <worker> --settings --managed-browser \
  --managed-browser-from "$PWD" --project-files --compare-profiles --verify-artifacts --out <out>
```

## Environment and repeatability

Omarchy 4.6.1 (Arch-based `x86_64`, Linux `7.3.6-17-omarchy`), Intel Core i5-10210U (4 cores / 8 logical processors), 3.6 GiB RAM + 7.2 GiB swap, Intel CometLake-U GT2 [UHD Graphics] (`i915`, Mesa `1:26.3.1-3`, `vulkan-intel` `1:26.3.1-3`, `vulkan-swrast`, `vulkan-icd-loader` `1.4.363.0-1`), `btrfs` root filesystem, and a 1.8 GiB RAM-backed `tmpfs` `/tmp`. Both `btrfs` and `tmpfs` were verified to support `user.*` extended attributes (`setfattr`/`getfattr`). Because `/tmp` holds only 1.8 GiB in RAM and staging multiple full native trees (each ~1.3 GiB with the frozen worker and Playwright browser payload) exceeds it, all heavy staging, handoff, rollout, and pytest commands redirected `TMPDIR`, `TMP`, `TEMP`, and `--basetemp` to a short directory on `btrfs` (keeping `AF_UNIX` `sun_path` well below Linux's 108-byte limit).

The graphical session ran Hyprland `0.57.2-12.1` on native Wayland (`wayland-1`, `eDP-1` `1366×768@60Hz`, scale `1`, usable `1366×744`, tiled single window `1342×720`) with rootless XWayland `24.1.15-1` (`:0`). An isolated headless Sway `1.12` instance (`WLR_BACKENDS=headless`, `xwayland disable`, private `XDG_RUNTIME_DIR`, `DISPLAY` unset) was used solely for pure-Wayland OS clipboard paste verification without touching the user's Hyprland clipboard.

The toolchain used Rust `1.100.1` (`2026-11-25`, matching the Windows report) for `x86_64-unknown-linux-gnu`, `clippy 0.1.100`, `rustfmt 1.11.0-stable` (installed via `rustup` with `--no-modify-path`), GCC `16.2.1`, Clang `23.1.5`, Node `26.12.0`, and Git `2.56.1`. Cargo checks used both lockfiles and the offline package caches with `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=1` to fit within 3.6 GiB RAM. The source environment `backend/.venv` ran `uv`-managed CPython `3.13.18` (86/86 `backend/requirements-linux-x86_64.lock` pins valid, 32/32 `data.v1` imports verified, `pip check` clean). Because `backend/worker_bundle.py`, `native_worker.py`, and `rust/host/src/bundle/manifest.rs` enforce exact CPython `3.13.15` for the frozen worker, the frozen worker (`variant1-worker`) was built in an isolated `uv`-managed CPython `3.13.15` virtual environment with PyInstaller `6.20.0` (760 entries, 367,913,154 bytes, including 25 relative `_internal` symlinks), leaving `backend/.venv` untouched.

Unlike the initial Windows machine, the checkout's `playwright-1.61.0` wheel (`playwright-core` `1.61.1-beta-1782139630000`) passed all 109/109 `RECORD` SHA-256 and byte-size checks with **0 hard links (`st_nlink > 1`)** and **0 symlinks**. `backend/.playwright-browsers` (`chromium-1228` 305 files, `chromium_headless_shell-1228` 289 files, `ffmpeg-1011` 4 files) had `INSTALLATION_COMPLETE`, executable bits, and 100% resolved `ldd` dependencies with **0 hard links** and **0 symlinks**. The checkout's `backend/.playwright-browsers` was kept strictly read-only as the clean staging input (`--managed-browser-from`), while runtime Python browser tests ran against an isolated copy with independent inodes. The bundled Linux desktop driver `bin/cua-driver` (`0.57.0`, x86-64 PIE ELF) had 0 missing shared libraries.

### Baseline (`c50ba9d7`)

| Check | Passed | Failed | Skipped or ignored |
|---|---:|---:|---:|
| Python, standard selectors | 5,506 | 0 | 2,085 |
| Python, expanded native selectors | 7,521 | 5 | 65 |
| Rust workspace | 1,474 | 1 | 79 |
| Rust workspace Clippy (`--all-targets -- -D warnings`) | — | 2 lints | — |
| Rust opt-ins, including relocated Chromium | 65 | 4 | 8 subprocess filters excluded |
| `variant1-workbench-files` (`tmpfs` and `btrfs`) | 23 | 0 | 0 |
| Desktop `default` | 731 | 0 | 0 |
| Desktop `smoke` | 742 | 0 | 0 |
| Desktop `bundled` | 692 | 0 | 0 |
| Desktop `bundled,smoke` | 703 | 0 | 0 |
| Graphical rollout, source and relocated | 76 | 0 | 0 |
| Supplemental graphical scenarios | 15 | 0 | 0 |
| Production startup + Python-only handoff | 0 | 2 attempts | — |
| Manual `.tar.gz` replacement & rollback (`prior` and `synth`) | 15 each | 0 | 0 |

Totals are per invocation or selector set. The four desktop configurations overlap (2,868 passing test executions combined; all four passed strict Clippy with 0 warnings). Rust workspace totals use each target's final `test result:` line across 113 blocks (106 `Running` + 7 `Doc-tests`), excluding 9 nested subprocess fixture `test result:` lines (1 in `session_checkpoint`, 1 in `commands`, 7 in `execution_paths`; a raw sum would over-count passed tests as 1,483). Root `cargo fmt --all -- --check` passed; desktop `cargo fmt` reported the same 6 pre-existing files under `rust/desktop/src/host/compare*` as the Windows report.

The standard Python run collected 7,591 tests and passed 5,506 with 0 failures and 2,085 skips across 72 reasons (`1,638.69s` pytest / `1,948.45s` wall). The expanded native baseline collected 7,591 tests (`3,745.30s` pytest / `3,764.20s` wall), passing 7,521 with 5 failures and 65 skips across 35 reasons (63 platform/case-sensitivity skips, 1 optional source-only speech engine, and 1 separate `VARIANT1_TEST_KERNEL_EXE` check that passed 1/1 in `early-native-checks.json`). Every one of the 5 expanded Python failures reduced to 2 Linux root causes (the `MainThread` driver comm assertion and the `bind()`-before-`listen()` race).

### Results after the Linux changes (`linrel1`)

Only 6 files under `rust/runtime/`, 4 files under `backend/`, and the promoted `scripts/test-native-linux-install.py` were changed in Phase 3A. `rust/desktop/` was untouched, so the four baseline desktop binaries and their 2,868 passing unit tests (and strict Clippy passes) remained unchanged. The frozen `3.13.15` worker and its contract digest (`103e3c04...`) also remained unchanged.

| Check | Passed | Failed | Coverage |
|---|---:|---:|---|
| Python, expanded native selectors (`linrel1`) | 7,527 | 0 | 65 skipped across 35 reasons (`4,007.15s` pytest) |
| Python, standard-mode delta (no Rust selectors) | 3 | 0 | 14 skipped (modified test modules; 1 new socket test) |
| Python, targeted repair check | 54 | 0 | All 5 baseline failures + related modules |
| Rust workspace (`linrel1`) | 1,475 | 0 | 79 ignored, strict Clippy passed (0 warnings) |
| Rust opt-in tests (`linrel1`, host `3.13.18` venv) | 68 | 1 | `artifact_tools`, `browser_legacy`, `browser_shutdown` fixed; sole failure is `continuity` `3.13.18` vs `3.13.15` mismatch |
| Rust `continuity` opt-in (isolated `3.13.15` mirror) | 1 | 0 | Passes when source `.venv` matches frozen worker `3.13.15` |
| `variant1-workbench-files` (`btrfs`) | 23 | 0 | Subset of workspace, also run separately |
| Desktop `default` / `smoke` / `bundled` / `bundled,smoke` | 731 / 742 / 692 / 703 | 0 | Unchanged from baseline; strict Clippy passed |
| Final matched graphical rollout (`linrel1-gate-01`) | 76 | 0 | 38 source (168 PNGs), 38 relocated (164 PNGs) = 332 verified captures |
| Supplemental graphical scenarios (baseline, unchanged desktop) | 15 | 0 | 75 captures (`--changes`, `--attachments`, `--terminal`, `--google-account`, `--details-window`) |
| Production desktop launches (`handoff-linrel1-01`) | 6 | 0 | Regular, trial, and implicit first-use (`SIGKILL` + `SIGINT`, 6/6 second-launch) |
| Two-way data transitions (`handoff-linrel1-01`) | 6 | 0 | Python, prior `8ae702c2` host, and prior `8ae702c2` package in both layouts |
| Manual `.tar.gz` replacement & rollback (`linrel1`) | 15 per pair | 0 | `prior` (`same_version: true`) and `synth` (`same_version: false`), with `--with-handoff` |

The standalone early checks (recorded in [additional-checks.json](evidence/linux-native/additional-checks.json)) also passed: `cargo native --check` (baseline and `linrel1`), `scripts/ci-linux-smoke.py` (`linux_smoke_ok UnsupportedDesktopAdapter 1`), `VARIANT1_TEST_KERNEL_EXE` frozen-worker identity (1/1), Rust FFI + kernel supervisor Python suites (70/70), `node scripts/test-workbench-files.js` (including Linux `user.variant-test` xattr + `system.posix_acl_access` ACL retention, `0o4640` setuid refusal, hard-link refusal, and atomic rename), and `node --test scripts/test-stage-native-playwright.js scripts/test-native-rollout.test.js` (19/19).

## Linux findings and root causes

| Area | Observed baseline failure and minimal change |
|---|---|
| **PDF fallback fonts** | `variant1-runtime` `tests/artifact_tools.rs` (`publication_pdf_uses_scoped_previews_and_refuses_lost_unicode` in workspace, and `publication_binary_exports_open_in_python_readers` in opt-ins) failed with `PDF font coverage cannot represent U+03AE` (`ή` in `"Αθήνα"`). Bundled `Variant1CJK*.ttf` lack `U+03AE` and Devanagari, and `rust/runtime/src/artifact_tools/publication/fonts.rs` hardcoded only Debian/Ubuntu `/usr/share/fonts/truetype/...` paths absent on Arch/Omarchy (and Fedora/RHEL/openSUSE/Alpine). Changed `FALLBACK` on Linux to ordered multi-distro candidate slices per slot (keeping Debian `DejaVuSans` priority first, then Arch/Fedora/Alpine `DejaVuSans`, `NotoSans`, `LiberationSans`, and `NotoSansDevanagari`), picking the first existing file passing `glyf`, embedding, and subsetting checks. |
| **Chromium non-ASCII profile path under cleared locale** | Opt-in `browser_legacy::existing_python_profile_reopens_in_place_and_preserves_recordings` failed because `Runtime::prepare()` cleared the child environment, defaulting to the `C` locale; Chromium's LevelDB `AsUTF8Unsafe()` then turned UTF-8 `"profile Δ"` into `""`, causing `open64("/LOCK")` `EACCES`. Injected `LC_CTYPE=C.UTF-8` on Linux in `rust/runtime/src/browser/transport/layout.rs` (with a unit test in `tests.rs`). |
| **Python backend `bind()`-before-`listen()` startup race** | Unpatched `test-native-handoff.py` failed 2/2 attempts (`145.72s` and `139.82s`) and 4 expanded Python tests (`test_rust_host_child_rollback`, `test_rust_host_greeting`, `test_rust_host_project_rebind`, `test_rust_host_release_handoff`) failed with `ConnectionRefusedError: [Errno 111]`. `backend/server.py` `_bind_server_socket()` called `sock.bind()` without `sock.listen()`, and Uvicorn wrote `python.json` during ASGI lifespan startup before calling `listen()`, while `direct()` in `backend/tests/test_rust_host_profile_owner.py` yielded immediately on `python.json`. Diagnostic telemetry showed 2/6 `direct()` starts hit `ECONNREFUSED` (`65.5–71.9 ms` before `/health` returned `200`). Added `sock.listen(2048)` in `_bind_server_socket()` (with regression test in `backend/tests/test_server_socket.py`) and polled `GET /health` in `direct()` until HTTP `200` with matching `instance_id`. |
| **Playwright `node` `/proc/<pid>/comm` on Linux** | Both `rust/runtime/tests/browser_shutdown.rs` (`managed_browser_shutdown`) and `backend/tests/test_native_external_browser.py` (`test_external_native_host_exit_retires_the_owned_browser_without_replay`) filtered for `name == 'node'`. On Linux, Node/libuv sets its main thread pthread name to `'MainThread'` (`/proc/<pid>/comm`), so `psutil.Process.name()` returns `'MainThread'` while `exe()` is `.../playwright/driver/node`. Updated both tests to match either `name()` or `Path(exe()).name`. Also raised the `run:settled` wait in `test_native_external_browser.py` from `frame()`'s hardcoded `12s` (which timed out once under load and passed in `12.90s` isolated) to `35s` matching `test_rust_host_managed_browser.py`. |
| **Linux Clippy `needless_bool`** | After PR #32's `#[cfg(windows)]` guards, `rust/runtime/src/coding/worktrees.rs:121` and `rust/runtime/src/mutation_worker/process.rs:247` triggered `clippy::needless_bool` on Linux. Split the `#[cfg(windows)]` / `#[cfg(not(windows))]` branches cleanly without `#[allow]` overrides; strict Clippy passes with 0 warnings. |
| **Automatic checkpoint restore patch check (`3.13.18` vs `3.13.15`)** | Opt-in `continuity::source_packaged_source_preserves_pinned_state_and_never_replays_effects` failed with `auto_restore_interpreter_mismatch` on the host checkout because `KernelConfig::source` (`rust/runtime/src/kernel.rs`) binds `<app_root>/backend/.venv/bin/python` (`3.13.18`, ignoring `VARIANT1_TEST_PYTHON`) while the frozen worker is `3.13.15`. An isolated checkout mirror with `backend/.venv` pointing to the `3.13.15` environment passed 1/1. This is intentional `Restore::Automatic` behavior (no code change). |
| **Agent-patch xattr parity (not changed)** | The workbench editor and host CLI (`rust/workbench-files/src/metadata.rs`) preserve Linux `uid`/`gid`, mode, and xattrs (`user.*`, `system.posix_acl_access`) and reject setuid/setgid, `security.*` xattrs, and hard links. By contrast, agent patch publication (`rust/runtime/src/files/disk.rs`) preserves xattrs/ACLs only on macOS (`COPYFILE_ACL \| COPYFILE_XATTR`), matching Python's macOS-only check. Recorded as a parity note. |

## Graphical evidence

`eframe 0.38.0` / `winit 0.30.13` / `wgpu 30.0.2` compiles both `wayland` and `x11` and opened on **native Wayland** (`xwayland: false`, `class: "variant1.native"`, `1342×720`) by default (`4.92s` probe, 4 RGBA PNGs). Unsetting `WAYLAND_DISPLAY` fell back cleanly to **XWayland** (`xwayland: true`, `1342×720`, `3.50s` probe, 4 PNGs).

On a `1366×768` (`1366×744` usable) display under Hyprland tiling, opening `variant1-desktop` alongside another window splits its width to `~668px`, below the `~940px` threshold (`650px` Settings pane + `260px` chat sidebar) where `rust/desktop/src/ui/settings/navigation.rs` collapses Settings into a `ComboBox`. Running all graphical suites on an empty Hyprland workspace (`9`, restoring workspace `2` afterward) gave single-window runs the full `1342×720` tile and kept multi-window runs (`--chat-windows`, `--details-window`) unoccluded.

Both the baseline rollout (`rollout-baseline`, `662.28s`) and the final matched rollout (`linrel1-gate-01`, `622.64s`) passed **76 / 76** on the first try (38 source / 168 PNGs + 38 relocated `Moved app Ω` / 164 PNGs = **332 verified PNG captures** each), with **0 stray processes**. All 4 `conflict.png` captures in `linrel1-gate-01` (source and relocated, normal and abrupt exit) were byte-identical (`b80ad87917bff4798ba3050e5a6afad33f29145f90e22ad275c6781b4fe2f2cc`). The independent combined verifier (`scripts/verify-native-rollout.js --target linux-x86_64`) verified `linrel1-gate-01` together with `handoff-linrel1-01` (6 production starts, 6 second-launch checks, 6 two-way handoffs, and all independently recorded SHA-256 digests).

The 15 supplemental smoke scenarios (`--changes` × 4, `--attachments` × 4, `--terminal` × 4 including Unix `openpty`/pipe fallback/`/bin/cat` cleanup, `--google-account` × 2 source, and `--details-window` × 1 source) all passed (**15 / 15**, **75 PNGs**, 0 stray processes) — **91 / 91** scenarios and **407 PNGs** combined with the 76-scenario rollout. Note `rust/desktop/src/smoke/attachments.rs` gates synthetic `Event::PasteImage` to `cfg!(windows)`, so Linux `--attachments` omits `paste-draft.png`.

| Screen | What to inspect |
|---|---|
| [Relocated first launch](evidence/linux-native/get-started.png) | Local setup opens on native Wayland without an account (`linrel1-gate-01`, `moved-get-started-quit`). |
| [Source checkpoint](evidence/linux-native/checkpoint-result.png) | Historical turn shows deliberate pre-approval refusal; Python panel shows 1 restored, 0 skipped (`linrel1-gate-01`). |
| [Source file conflict](evidence/linux-native/conflict.png) | Editor retains unsaved draft and reports an external change to Unicode `Notes 東京.md` (`linrel1-gate-01`). |
| [Wayland clipboard paste](evidence/linux-native/wayland-clipboard-paste.png) | Real pure-Wayland `wl-copy` text (`PASTED_TXT`) and PNG image (`Pasted image.png`) paste in isolated headless Sway. |

### Real Git, linked worktrees, clipboard, and file chooser

- **Real `/usr/bin/git` (`2.56.1`) + CRLF + linked worktree:** Because `scripts/test-rust-desktop.js` restricts `--linked-worktree` to `win32`, a scratch wrapper injected real `/usr/bin/git` fixtures into `variant1-desktop` `Review changes` (without modifying tracked files) for both a regular repository (`3.88s`) and a `git worktree add` linked worktree (`3.91s`). Both verified staged and unstaged diffs, untracked `:new.txt`, an unchanged CRLF control (`.gitattributes` `text eol=crlf`, CRLF on disk / LF in index, absent from the 3 review rows), and exact inode/mode/mtime/ctime/byte preservation of the repository, worktree, and `.git/index`.
- **Isolated pure-Wayland OS clipboard paste:** Inside headless Sway `1.12` (`WLR_BACKENDS=headless`, `xwayland disable`, private `XDG_RUNTIME_DIR`, `DISPLAY` unset — never touching the user's Hyprland clipboard), both `wl-copy` text paste and `wl-copy --type image/png` paste via `wtype -M ctrl v -m ctrl` succeeded (`PASTED_TXT` and `Pasted image.png` attachment chip via `egui-winit`'s `arboard?/wayland-data-control`).
- **In-app file chooser (`+ → Choose files…`):** Linux uses the built-in `ui::directory::Browser` (no `rfd`/portal/`zenity` dependency). The `+` popup menu (`Choose files…`, `Mention a peer…`) opened cleanly in headless Sway, and all 20 relevant desktop unit tests (`ui::directory::*` [8], `ui::attachments::paste::*` [3], `workbench::changes::*` [9] — including symlink/hardlink omission and external replacement refusal) passed. Driving a pointer click inside the `Choose files…` modal was not executed interactively because headless Sway `seat0` has `Capabilities: 0` (no pointer device) and the `egui` popup closes on `Tab`.

### Managed browser tree integrity

Before and after both the baseline and `linrel1` Rust opt-in runs, the relocated staged installation with managed browser (`--verify-installation`) and byte-level directory manifests matched with **0-byte diffs** (unlike Windows' transient `debug.log` mutation). The checkout's `backend/.playwright-browsers` also remained unchanged (`0` `.log` files) across all graphical, handoff, and expanded Python runs.

## Manual replacement, interrupted update, and rollback

Because no Linux replacement helper existed, [scripts/test-native-linux-install.py](../scripts/tests/test-native-linux-install.py) was added (matching `test-native-macos-install.py` and `test-native-windows-install.py`). It packages a staged flat Linux application directory into a PAX `.tar.gz` archive (preserving relative `_internal` symlinks and executable modes while rejecting `..`, absolute paths, hard links, device/FIFO nodes, setuid/setgid bits, and escaping symlinks) and performs atomic non-replacing directory moves via Linux `SYS_renameat2(..., RENAME_NOREPLACE)`.

All **15 checks** passed (`previous_ready`, `cancel_before_prepare`, `truncated`, `damaged`, `wrong_digest`, `incomplete_tree`, `clean_install`, `wrong_record`, `cancel_before_replacement`, `occupied_target`, `interrupted_before_promotion`, `replacement`, `prior_retained`, `rollback`, `candidate_retained`) on **both** pairs for both baseline and `linrel1`:

1. **`prior` (`8ae702c2`, `0.1.1-preview.4`) → `candidate-linrel1` (`0.1.1-preview.4`)** (`same_version: true`): archive `216,333,285` bytes (`778` entries, `523,763,646` expanded bytes).
2. **`synth` (`8ae702c2` with version `0.1.1-preview.3.linuxlab.1`) → `candidate-linrel1` (`0.1.1-preview.4`)** (`same_version: false`): archive `216,333,285` bytes (`778` entries, `523,763,646` expanded bytes).

With `--with-handoff`, each rehearsal verified 3 turns, 6 messages, 5 provider calls, 5 rejected duplicate submissions, 2 run settlements, 2 budget events, 2 budget charges, 1 tool admission, 1 tool outcome, 5 retained artifact objects and 5 grants, 1 cell execution on the candidate worker, 1 rollback cell execution on the prior worker, and unchanged original and pre-rollback backup profiles. As on Windows, an abrupt exit (`os._exit(23)`) after moving the live folder aside leaves a gap where the live path is absent until the operator re-verifies and restores the backup.

## Remaining Linux limitations and blockers

- **Native Linux packaging is manual and unsigned (updated 2026-12-21):** `scripts/package-linux-appimage.py` builds a verified AppImage from a staged tree and `scripts/install-linux-native.py` handles user-space install, upgrade, rollback, explicit recovery and uninstall with `.desktop` entry, five hicolor icon sizes and launcher symlink. Neither script is wired into `package.json`, CI, or release workflows; there is no `.deb`, `.rpm`, Flatpak, publisher signing, release feed, automatic updater, or unattended interrupted-update recovery (recovery is the explicit `install-linux-native.py recover` command; interruption hooks are test-only). `appimagetool` (`e8c1169c…`, static FUSE runtime) is an external build input.
- **Desktop integration scope (updated 2026-12-21):** Installed `.desktop` entry, icons and launcher symlink are validated; there is no login-item/autostart toggle or `/usr/bin` symlink.
- **Linux system tray, embedded browser, and desktop control (updated 2026-12-21):** The pure-Rust `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` tray (zbus, no GTK/libappindicator) is live-verified on Quickshell `0.3.2` including Show, Settings, Live Logs, Quit, disable/re-enable, and embedded ARGB32 icon rendering (empty `IconName` so hosts use `IconPixmap`). It is opt-in per launch through Settings → General → Desktop and unavailable in trial profiles by design. `browser.rs` (WebKit) remains macOS-only; `bin/cua-driver` stages and verifies (`0.57.0`), while native desktop-control action sessions remain macOS-only.
- **Worker-only setup and launch defaults (updated 2026-12-21):** A fresh checkout copy with `npm run setup:backend -- --native` created a worker-only CPython `3.13.18` `.venv` (`pip check` clean, `data.v1` verified); `setup-python.test.js` (8/8), `test-start-desktop.js`, `npm start -- --check` and `npm run dev -- --check` pass. `npm start` Rust default launch, second-launch forwarding, clean SIGINT exit and explicit `--electron` fallback were verified with isolated data directories.
- **Agent-patch xattr/ACL preservation (updated 2026-12-18):** `rust/runtime/src/files/disk/linux_xattr.rs` now preserves `user.*` extended attributes and `system.posix_acl_access` POSIX ACLs across runtime agent patch commits, cancellation rollbacks, and crash-recovery rollbacks on both `btrfs` and `tmpfs` (including `0o400` read-only files and inherited parent default-ACL stripping, failing closed on `security.capability`/`security.ima`/`security.evm`; see [2026-12-18 follow-up](evidence/linux-native/2026-12-18/README.md)). Unprivileged boundaries remain explicitly outside parity: cross-owner `uid`/`gid`, `trusted.*`, privileged `security.*`, and cross-owner setuid/setgid (`0o6000`).
- **PDF/font prerequisites:** Publication PDF export reads fixed system TrueType (`glyf`, subsettable/embeddable, ≤ 32 MiB) fallback font paths without runtime Fontconfig queries (tested with `noto-fonts 1:2026.12.01-1` on Arch/Omarchy; Debian/Ubuntu requires `fonts-dejavu-core` + `fonts-noto-core`, Fedora/RHEL requires `dejavu-sans-fonts` + `google-noto-sans-fonts` + `google-noto-sans-devanagari-fonts`). Hosts lacking all listed fallback fonts fail closed on non-CJK/Latin Unicode glyphs.
- **Exact Python `3.13.15` patch match for automatic checkpoint restore:** `Restore::Automatic` refuses cross-patch restore (e.g. source `3.13.18` vs frozen worker `3.13.15`, preserved as the mismatch control); matching CPython `3.13.15` passes `1/1` in both `linrel2` and the combined `#31 + #32 + #33` snapshot, and explicit `Restore::Reviewed` succeeds across `3.13.x`.
- **Interactive file-chooser modal click (closed 2026-12-21):** The earlier 16–18 December headless Sway run could not drive a pointer (`seat0` had no pointer capability). The 21 December delivery added a local `zwlr_virtual_pointer_manager_v1` pointer helper inside private headless Sway and verified the full `+ → Choose files…` flow with real pointer clicks: folder navigation, selecting `alpha.txt` + `beta.md`, `Attach (2)`, three attachment chips, and removal 3→2→1→0 (23/23 checks; [delivery report](evidence/linux-native/2026-12-21/README.md)).
- **Scope exclusions:** Live model endpoints, real provider accounts, hardware microphone/dictation, package signing, and non-Arch/X11-only desktop environments remain outside demonstrated coverage.

## Linux build identifiers

The [full manifest](evidence/linux-native/executables.json) records all baseline, `prior`, `synth-reference`, and `linrel1` binaries, staged trees, and verification receipts.

| Component | SHA-256 |
|---|---|
| Baseline production host (`c50ba9d7`) | `e24cca3fdd09ea228a4b8047162ce021d6bbac900346cc64cbd6e3071f5500c1` |
| Repaired production host (`linrel1`) | `124d50c1f2dc02b3f0ce8e92066d9d28669523568b12d6fcbe40c2a11872cf18` |
| Repaired `libvariant1_host.so` (`linrel1`) | `73bec03030f07b796ad09781ba36ef36cf8bdec8d0cfab18146340040b40f22d` |
| Bundled production desktop (unchanged) | `4a2e2fcfe461fcd20955064b2e433a414df25945f398ed6e9a0c50def7e4380a` |
| Frozen CPython `3.13.15` worker | `958610cac726e392ca88b6689551be273d476b459914fbdeee84aa9232de07cf` |
| Frozen worker contract | `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13` |
| `cua-driver` (`0.57.0`) | `07fe7be4b4b0c5d74db853225f9513196482e754c80a3a6f7ce0066c543f1c03` |
| Lean `linrel1` staged tree | `e86fae9969851e1d883e52ff7a9024fbb86174fed08889d7ecb474536f3637c2` |
| `linrel1` staged tree (browser + driver) | `743bf44edd63d207087883a81c5f34f525c2775ae6238c32c216f13f8194c49f` |
| Managed browser payload (`playwright-1.61.0` + Chromium `1228`) | `e96349d278aeebd44f8e3c2ad791106d598998ef8da7661df943ae35ffc485e9` |
| Verified prior native host (`8ae702c2`) | `85d03cb57f62228555fe780bfa20997dd30308e12658da45f0808076dc806562` |
| Verified prior native tree (`8ae702c2`) | `47a43f7bc3cd9a098663334ef6fc496eddcd57ca838141651b7798e216ebcb36` |
| Final graphical report (`linrel1-gate-01/checks.json`) | `135dd9a285799a9508d33e4d373d9fc585279741fb16cd07c929c2d27d22cf0d` |
| Matching production handoff (`handoff-linrel1-01.json`) | `2e263144d15ab54c7afaf6d65580591c642fe2393a593d0d5a64fa82c127612f` |
| Manual install rehearsal script (`scripts/test-native-linux-install.py`) | `00193fc3058da54c2d756046eea61413cb7ac0325cda08e0d7c5bf369050861d` |

## Reproduction notes

These paths and commands target the historical Linux builds. For the current
checkout, see [validation](VALIDATION.md) and the [AppImage outline](#native-appimage-installer-and-tray-delivery-21-december-2026).

Use a clean Linux x86_64 checkout, disposable `TMPDIR` on a disk-backed filesystem (not a small `tmpfs`), empty local data roots, and synthetic services. Ensure `rustc` is on `PATH` (or set `RUSTC`) when running `test-native-rollout.js` because `--local-models` compiles a local simulator binary. On tiling compositors with a `1366×768` display, run graphical suites on an empty workspace so single windows stay wider than `940px` and secondary viewports stay unoccluded.

```sh
export TMPDIR=/path/to/disk/tmp TMP=/path/to/disk/tmp TEMP=/path/to/disk/tmp
export RUST_TEST_THREADS=1 CARGO_BUILD_JOBS=2
export PATH="$HOME/.cargo/bin:$PATH" RUSTC="$HOME/.cargo/bin/rustc"

cargo native --check
cargo fmt --all -- --check
cargo build --release --locked --offline --workspace
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace --no-fail-fast
cargo test --locked --offline -p variant1-workbench-files

for features in default smoke bundled bundled,smoke; do
  flags=(--locked --offline --manifest-path rust/desktop/Cargo.toml)
  [ "$features" != default ] && flags+=(--features "$features")
  cargo build --release "${flags[@]}"
  cargo clippy "${flags[@]}" --all-targets -- -D warnings
  cargo test "${flags[@]}" --no-fail-fast
done
```

For the expanded native Python suite, copy `backend/.playwright-browsers` to a separate runtime directory `$BROWSERS` so the checkout remains untouched for `--managed-browser-from`, and point `BIN`, `WORKER`, and a short `FRESH_TEST_ROOT` at the release directory, frozen CPython `3.13.15` worker, and disposable btrfs temp root:

```sh
export VARIANT1_RUST_HOST="$BIN/variant1-host"
export VARIANT1_RUST_KERNEL_SUPERVISOR="$BIN/variant1-kernel-supervisor"
export VARIANT1_RUST_HOST_SERVICES="$BIN/libvariant1_host_services.so"
export VARIANT1_RUST_EXECUTION_HOSTS="$BIN/libvariant1_execution_hosts.so"
export VARIANT1_RUST_MODEL_STREAM="$BIN/libvariant1_host.so"
export VARIANT1_RUST_TEST_WORKER="$WORKER"
export VARIANT1_RUST_TEST_BROWSER=1
export VARIANT1_BROWSER_NATIVE_TEST=1
export PLAYWRIGHT_BROWSERS_PATH="$BROWSERS"
export VARIANT1_BROWSER_TEST_CHROME="$BROWSERS/chromium-1228/chrome-linux64/chrome"
export VARIANT1_TEST_CHROME_EXE="$VARIANT1_BROWSER_TEST_CHROME"

node scripts/test-python.js tests \
  "--basetemp=$FRESH_TEST_ROOT" -o tmp_path_retention_policy=failed \
  -p no:cacheprovider -vv -rs --tb=short --durations=30 -o faulthandler_timeout=300 --color=no
```

Run the Rust opt-in tests with `VARIANT1_TEST_PLAYWRIGHT_ROOT="$PWD"`, `VARIANT1_TEST_PLAYWRIGHT_APP` pointing to a copy of the relocated staged app with browser, `VARIANT1_TEST_PYTHON="$PWD/backend/.venv/bin/python"`, `VARIANT1_RUST_TEST_WORKER="$WORKER"`, and `PIP_NO_INDEX=1`:

```sh
cargo test --locked --offline --workspace --no-fail-fast -- --ignored \
  --skip child_fixture --skip verify_environment --skip fixture_recipe --skip pipe_fixture \
  --skip coding_fixture_check_process --skip command_fixture --skip storage_fixture --skip ws_fixture
```

Run `scripts/test-native-rollout.js` with `--settings --managed-browser --managed-browser-from "$PWD" --project-files --compare-profiles --verify-artifacts`, `backend/.venv/bin/python -IB scripts/test-native-handoff.py` with `--managed-browser --managed-browser-from "$PWD" --production-startup --first-launch --second-launch` plus `--previous-host` / `--previous-app`, cross-check both with `scripts/verify-native-rollout.js --target linux-x86_64`, and run `backend/.venv/bin/python -IB scripts/test-native-linux-install.py --with-handoff` for the manual `.tar.gz` replacement and rollback rehearsal.
