# Linux x64 native delivery · 21 December 2026

[Back to the Linux qualification guide](../../LINUX_NATIVE_QUALIFICATION.md) · [Builds](builds.json) · [Installer lifecycle](lifecycle.json) · [Desktop](desktop.json) · [Rollout](rollout.json) · [Supplemental](supplemental.json) · [Rust](rust.json) · [Backend](backend.json)

**Result:** the browser-enabled Linux native AppImage, user-space XDG installer, desktop integration and Linux system tray are implemented and verified on branch `codex/linux-native-delivery` with disposable profiles and synthetic services. All checks below passed on the final rebuilt artifacts; publisher signing, a release feed/automatic updater, CI/release packaging and native desktop-control action sessions remain open.

![Tray drawer showing the V-1 icon](tray-drawer-v1.png)

![Clipboard paste and three attachment chips in the composer](clipboard-attachments.png)

## Which code ran

| Source | Git identity |
|---|---|
| Base (PR #31 tip) | `535851ba5c2eacddec483b969654c658daeb5187` |
| Code commit on `codex/linux-native-delivery` | `d5b0489428c02e1817e4cdf28fa4c25ccb8453b8` |
| Code tree | `8ab3f2a1cd7c93b7e1f7f557a13cd52982612cd8` |
| Target | separate draft PR targeting `codex/pr31-rust-migration` |

Implemented in the code commit:

- **Linux system tray** (`rust/desktop/src/tray/linux.rs`, `tray.rs`, `ui.rs`, `ui/exit.rs`, `ui/settings.rs`, `Cargo.toml`/`Cargo.lock`): pure-Rust `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over `zbus 5` (no GTK/libappindicator C runtime). Publishes Show, Settings, Live Logs and Quit; `IconName` is empty so hosts use the embedded 32x32/64x64 network-order ARGB32 `IconPixmap` (Quickshell previously drew a missing-icon placeholder for a non-empty `IconName` with no installed theme icon). Wired into Settings → General → Desktop as an opt-in per launch.
- **AppImage packager** (`scripts/package-linux-appimage.py`): builds an AppImage from a host-verified staged tree; rejects setuid/setgid, hard links, absolute or escaping symlinks and unsafe tool paths; embeds `AppRun`, `.desktop`, five hicolor icons and `AppDir` safety metadata; round-trip extracts and verifies the payload with the trusted `variant1-host --verify-installation` before publishing a receipt.
- **User-space XDG installer** (`scripts/install-linux-native.py`): `install`, `upgrade`, `rollback`, `recover`, `uninstall`, `status`; atomic `renameat2(RENAME_NOREPLACE)` moves, SHA-256 verification, journaled pending transactions, `.desktop` entry, five hicolor icon sizes, launcher symlink and desktop/icon cache refresh. Cancellation hooks (`before_prepare`, `after_prepare`, `before_replace`) and interruption hooks (`install_after_replace`, `upgrade_after_backup`, `upgrade_after_replace`, `rollback_after_aside`) exercise recovery; uninstall preserves user profiles and unrelated prefix files.
- **Focused tests** (`backend/tests/test_native_linux_appimage.py`): 17 packager/installer/recovery/safety unit tests.

## Build identities

| Component | SHA-256 / value |
|---|---|
| `variant1-desktop` release `bundled` (final AppImage) | `bc1fba50c01717b7dc923a50d14c9284f7565b7a3b8835f92338431271efaba7` |
| `variant1-desktop` release `smoke` (source smoke) | `f79177f7eaa1061a0f01ee1d36f81d27aa8506bd41fb97dffefa5c453a54f295` |
| `variant1-desktop` release `bundled,smoke` (moved smoke) | `35a25c5693dcd600b8166fba021215ac29d77670248c8dace3e75e8918822230` |
| `variant1-host` | `68bc9fd4c9c9a910b0a9a4c3741cca00426017f8d92bb3603273e5910c19b3be` |
| Frozen CPython 3.13.15 worker | `958610cac726e392ca88b6689551be273d476b459914fbdeee84aa9232de07cf` |
| Worker contract | `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13` |
| Managed browser payload (`playwright-1.61.0` + Chromium `1228`) | `e96349d278aeebd44f8e3c2ad791106d598998ef8da7661df943ae35ffc485e9` |
| `cua-driver` (`0.57.0`) | `07fe7be4b4b0c5d74db853225f9513196482e754c80a3a6f7ce0066c543f1c03` |
| `appimagetool` static x86_64 AppImage | `e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03` |
| Browser-enabled staged tree | `94241847d7ff4f013ed0f2146a793647f6558fd348db9b81ad4168f045316bca` |
| **AppImage v2** (browser-enabled, `0.1.1-preview.4`) | `VARIANT-1-native-0.1.1-preview.4-x86_64-94241847d7ff4f01.AppImage` · `478,255,608` B · `d49ba73889f5ed16af77487a07608d8b6380de6255900f0dc7f16de57a822a60` |
| AppImage v1 synthetic prior version (`0.1.1-preview.3.linuxlab.1`) | `VARIANT-1-native-0.1.1-preview.3.linuxlab.1-x86_64-d6fe7bed44ecf9ea.AppImage` · `181,234,168` B · `e15c8cf03a139a78d042e23c8da20cb02073751bec62367ada12472db9b133a5` |
| `scripts/install-linux-native.py` | `fe308c1b6b6a584a7fef06e19a359750b7ade26a9526c2a1cf5a8c7af6cdc8f6` |
| `scripts/package-linux-appimage.py` | `b41caec6faa10e74e8157a919e63cf142c70f4743b98b27bb572131cfa8162e9` |
| `backend/tests/test_native_linux_appimage.py` | `fc9dea15342de7839903d6ac24c69cf7cb182cfc79e0092744f0f219b1cf972a` |

## Verification summary

| Check | Result | Evidence |
|---|---|---|
| Rust format (`cargo fmt --all -- --check`, desktop `cargo fmt -- --check`) | PASS | [rust.json](rust.json) |
| Rust workspace strict Clippy (`--all-targets -- -D warnings`) | PASS, 0 warnings | [rust.json](rust.json) |
| Rust workspace tests | **1,480 passed, 0 failed, 79 ignored** (113 blocks) | [rust.json](rust.json) |
| Rust desktop tests: `default` / `smoke` / `bundled` / `bundled,smoke` | **768 / 779 / 729 / 740 passed, 0 failed**; all 4 strict Clippy configs 0 warnings | [rust.json](rust.json) |
| Rust `variant1-workbench-files` | **23/0** on `btrfs` and **23/0** on `tmpfs` | [rust.json](rust.json) |
| Rust opt-ins: `packaged_worker` (3.13.15) / `browser_legacy` / `browser_shutdown` | **4/0** / **1/0** (2 filtered) / **1/0**; checkout browser payload 0-byte diff, 0 `.log` files | [rust.json](rust.json) |
| AppImage build + round-trip verify | v2 **1,560 entries, 26 relative symlinks, `extract_verified: true`**; v1 **803 entries, 26 symlinks, `extract_verified: true`**; both verified by `variant1-host --verify-installation` | [builds.json](builds.json) |
| Installer lifecycle (final v1/v2 AppImages) | **PASS** — 17 steps: install cancels ×3; install v1; upgrade cancels ×3; `upgrade_after_backup` crash + recover; `upgrade_after_replace` crash + recover; clean upgrade v2; `rollback_after_aside` crash + recover (returned preserved); re-upgrade + clean rollback; final upgrade v2; Wayland FUSE + X11 extract-and-run launches; uninstall with profile/unrelated markers preserved | [lifecycle.json](lifecycle.json) |
| Live desktop GUI (final AppImage) | **86/86 PASS** — tray **56/56**, launches **30/30** | [desktop.json](desktop.json) |
| Full 76-scenario desktop rollout | **76/76 runs, 332 verified PNG captures** (source smoke + moved `Moved app Ω`, `--settings --managed-browser --project-files --compare-profiles --verify-artifacts`) | [rollout.json](rollout.json) |
| Supplemental smoke (`--attachments`, `--changes` × source/moved × quit/abrupt) | **8/8 runs, 40 PNG captures** | [supplemental.json](supplemental.json) |
| Clipboard + file chooser (private headless Sway) | **23/23 PASS** (3 consecutive runs) | [desktop.json](desktop.json) |
| Default launchers, worker-only setup, Electron fallback | all PASS | [desktop.json](desktop.json), [backend.json](backend.json) |
| Python unit tests (`test_native_linux_appimage.py` + `test_native_linux_install.py`) | **17 passed** | [backend.json](backend.json) |
| Python delivery + real managed-Chromium browser tests | **35 passed, 1 skipped** (darwin-only) | [backend.json](backend.json) |
| CPython compatibility | source `.venv` **3.13.18**; frozen worker **3.13.15** manifest/contract/runtime/live readiness probe match; `pip check`, 86-pin lock validation and `data.v1` verification PASS | [backend.json](backend.json) |

## AppImage packaging

The final browser-enabled tree was staged with the trusted host, then packaged and round-trip verified:

```sh
export TMPDIR=<lab-tmp> TMP=<lab-tmp> TEMP=<lab-tmp>
FIN=<delivery>; ROOT=<repo>

"$FIN/bins/variant1-host" --stage-installation \
  --desktop "$FIN/bins/variant1-desktop-bundled" \
  --worker "<lab>/worker-stage/root/bin/variant1-worker" \
  --out "$FIN/staged-browser" \
  --managed-browser-from "$ROOT" \
  --desktop-driver-from "$ROOT/bin/cua-driver" > "$FIN/staged-browser.json"
"$FIN/bins/variant1-host" --verify-installation "$FIN/staged-browser" --record "$FIN/staged-browser.json"

"$ROOT/backend/.venv/bin/python" -IB scripts/package-linux-appimage.py \
  --staged-app "$FIN/staged-browser" --record "$FIN/staged-browser.json" \
  --host "$FIN/bins/variant1-host" \
  --host-sha256 68bc9fd4c9c9a910b0a9a4c3741cca00426017f8d92bb3603273e5910c19b3be \
  --tree-sha256 94241847d7ff4f013ed0f2146a793647f6558fd348db9b81ad4168f045316bca \
  --appimagetool "<lab>/tools/appimagetool-x86_64.AppImage" \
  --out-dir "$FIN/appimage-v2"
```

`make_archive`/AppImage receipts record `appdir_safety` and `extracted_safety` (entries, relative symlinks), `desktop_sha256`, `worker_sha256`, `worker_contract_sha256`, `managed_browser_sha256`, `desktop_driver_sha256`, `stage_sha256`, `appimagetool_sha256` and `extract_verified`. The v1 synthetic prior version (`0.1.1-preview.3.linuxlab.1`) was packaged the same way from the prior synthetic tree for upgrade/rollback rehearsal.

## Installer lifecycle

The final lifecycle used the real packaged AppImages and a private prefix/XDG/bin layout. It verified:

1. Install cancellations at `before_prepare`, `after_prepare`, `before_replace` (rc 3, no live file).
2. Clean v1 install, `desktop-file-validate`, launcher symlink, hicolor icon presence.
3. Upgrade cancellations at the same three points (live v1 digest unchanged).
4. Interrupted upgrade at `upgrade_after_backup` and at `upgrade_after_replace` (rc 2/23) followed by `recover` restoring the verified previous AppImage and reinstalling integration; both recovered cleanly.
5. Clean upgrade to v2, desktop-entry version `X-VARIANT1-Version=0.1.1-preview.4`.
6. Interrupted rollback (`rollback_after_aside`) + `recover` (returned retained, v1 restored), then clean rollback and re-upgrade.
7. Final v2 installation launched via Wayland FUSE and X11 `APPIMAGE_EXTRACT_AND_RUN=1` (`--trial-profile`), second launch forwarded rc 0, SIGINT exited cleanly (Wayland FUSE rc 0; X11 process-group SIGINT terminated the AppImage runtime wrapper).
8. Clean uninstall removed live/backup/candidate/returned/state, `.desktop`, launcher symlink and hicolor icons while preserving trial/data profile markers and an unrelated file in the prefix.

The lifecycle script uses the supported raw-desktop flag `--trial-profile <absolute existing dir>`; `--profile-dir` is only accepted by the `npm start` wrapper (the raw AppImage rejects it with `Use --trial-profile followed by one absolute path to an existing copy`). Evidence: [lifecycle.json](lifecycle.json).

## Desktop integration, tray and launch verification

Final AppImage (`d49ba738…22a60`, desktop `bc1fba50…aba7`, host `68bc9fd4…b3be`, staged tree `94241847…6bca`) was installed into a private prefix/XDG/bin layout and verified on Hyprland 0.57.2 / Quickshell 0.3.2 (Wayland `wayland-1`, XWayland `:0`), workspace 9, with the user's workspace restored afterwards.

- **Tray (56/56):** Settings → General → Desktop checkbox `Show a system tray icon for this launch` registers `org.kde.StatusNotifierItem-<pid>-<seq>/StatusNotifierItem`; item properties (`Id=variant1-native`, `Title=VARIANT-1`, `Category=ApplicationStatus`, `Status=Active`, `IconName=""`, `Menu=/MenuBar`, `IconPixmap` 32x32 + 64x64 ARGB32, `ToolTip`); dbusmenu `GetLayout` returns `Show VARIANT-1`, `Settings…`, `Live Logs…`, `Quit VARIANT-1`; live `Event(2)` opens Settings, `Event(3)` renders Live Logs (Escape returns), `Event(1)`/Activate keeps window focused, toggle off releases the bus name, toggle on creates a new item `-2` with the same 4 items, and `Quit VARIANT-1` (`Event(4)`) exits rc 0 in 1 s with empty watcher and zero logs.
- **Tray icon fix:** earlier build published `IconName=variant1-native`, which Quickshell 0.3.2 preferred over `IconPixmap` and rendered as a magenta missing-icon placeholder (`#d900d8`) for a raw AppImage with no theme icon. Publishing `IconName=""` makes Quickshell use the embedded pixmap; final hover screenshot has **0 magenta pixels** in bar/drawer/frame, 2 green V-1 dash pixels `(1196,755)/(1197,755)` and 164 white pixels in the revealed drawer (before: 71 magenta pixels, 0 green). See [tray-drawer-v1.png](tray-drawer-v1.png), [tray-bar-v1.png](tray-bar-v1.png) and `desktop.json`'s `tray_icon_fix`.
- **Launches (30/30):** installed launcher Wayland FUSE `--trial-profile` (`xwayland=false`, `[1342,720]`, startup 1 s); second launch rc 0 in 1 s with the same single window/PID; SIGINT clean exit rc 0, 0-byte logs; restart with a new PID connected in 5 s; compositor window close auto-exited rc 0 without prompt; raw AppImage rejects `--profile-dir` (rc 1) and accepts `--trial-profile`; `gtk-launch variant1-native` with isolated `XDG_DATA_HOME` and non-trial `VARIANT1_NATIVE_DATA_DIR` launched and connected (profile locks/data created); XWayland `APPIMAGE_EXTRACT_AND_RUN=1` with `WAYLAND_DISPLAY` unset opened `variant1.native` with `xwayland=true` and exited cleanly rc 0.
- **Integration artifacts:** `.desktop` validates (`desktop-file-validate` rc 0) with `TryExec`, quoted `Exec="<live>" %U`, `Icon=variant1-native`, `StartupWMClass=variant1.native`, `X-VARIANT1-Version=0.1.1-preview.4`; launcher symlink points to the live AppImage; hicolor icons 16/32/64/256/1024 are valid PNGs.

## Wayland/X11, managed browser, files, attachments, clipboard

- **Full rollout (76/76 runs, 332 PNGs):** `scripts/test-native-rollout.js` ran source smoke (`f79177f7…`) and moved bundled,smoke (`35a25c56…`) builds with host `68bc9fd4…` and worker `958610ca…`, `--settings --managed-browser --managed-browser-from <repo> --project-files --compare-profiles --verify-artifacts`. It staged a browser-enabled app (`staged.tree_sha256=f445c2fe…`, `managed_browser_sha256=e96349d2…`), covered all scenario/setting/compare/verify cases with normal and abrupt exits, and verified every capture PNG. Evidence: [rollout.json](rollout.json).
- **Supplemental smoke (8/8 runs, 40 PNGs):** `--attachments` and `--changes` on source (`f79177f7…`) and staged moved (`35a25c56…`) builds, normal and abrupt exits, all rc 0 (`attachments` 3 turns/2 chats/5 captures; `changes` 2 turns/2 chats/5 captures). Linux `--attachments` intentionally omits the Windows-only synthetic image-paste capture; real clipboard paste is covered below. Evidence: [supplemental.json](supplemental.json).
- **Isolated pure-Wayland clipboard and file chooser (23/23, 3 consecutive passes):** in private headless Sway 1.12 (`WLR_BACKENDS=headless`, xwayland disabled, private `XDG_RUNTIME_DIR`, `DISPLAY`/DBus/Hyprland env unset; real Hyprland clipboard untouched), the final AppImage launched (`app_id=variant1.native`, connected in 4 s). With `wl-copy` + `wtype Ctrl+V`: text `PASTED_TXT` appeared in the focused composer (0→250 bright text pixels), and a synthetic 96×64 PNG produced the `Pasted image.png ×` chip. Using a local `zwlr_virtual_pointer_manager_v1` pointer helper in the private compositor, the `+` popup opened, `Choose files…` rendered the built-in chooser, a disposable folder listed `alpha.txt`/`beta.md`, selecting both enabled `Attach (2)`, attaching produced 3 chips, and clicking each chip removed them 3→2→1→0. App SIGINT exited rc 0 with 0-byte logs and the private compositor/clipboard processes were cleaned up. Evidence: [desktop.json](desktop.json) (`clipboard_and_picker`) and [clipboard-attachments.png](clipboard-attachments.png).
- **Managed Chromium on the browser-enabled package:** rollout's `managed-browser` scenario (managed-only selection, settings and review captures) passed in source and moved runs; Rust opt-ins `browser_legacy` and `browser_shutdown` passed; Python real headless-Chromium tests (`test_rust_host_managed_browser.py`, `test_native_external_browser.py`) and managed-browser staging verification (`test_rust_host_native_stage.py`) passed in the 35/1 run. Checkout and runtime browser payload hashes were unchanged; the checkout payload has 0 `.log` files after all runs.
- **Project files and changes:** rollout `files` scenario (2 runs: source and moved, quit/abrupt) plus 4 `--changes` smoke runs passed; desktop `workbench::changes::*` tests are part of the 729 bundled desktop passes; `variant1-workbench-files` 23/0 on both btrfs and tmpfs.

## Default launches, worker-only setup, Electron fallback

- **Clean worker-only checkout:** a fresh `git archive HEAD` copy with `VARIANT1_PYTHON=cpython-3.13.18` ran `npm run setup:backend -- --native` rc 0: created a fresh `backend/.venv`, installed only `backend/requirements-native-source.txt` (worker deps), `pip check` clean and `verify-backend-data.py` `Verified data.v1 ef693a8d…`.
- **Launcher checks:** `node --test scripts/setup-python.test.js` 8 pass/0 fail, `node scripts/test-start-desktop.js` passed, `node --test scripts/test-stage-native-playwright.js scripts/test-native-rollout.test.js` passed; `npm start -- --check` rc 0, `npm run dev -- --check` rc 0.
- **Rust default launch:** `npm start -- --profile-dir <delivery>/npm-profile` opened a `variant1.native` native Wayland window (`xwayland=false`, `[1342,720]`); a second launch returned rc 0 in 2 s leaving one window; SIGINT to the process group exited rc 0 with no window.
- **Explicit Electron fallback:** `npm start -- --electron` (with isolated `VARIANT1_E2E_DATA_DIR`, XDG dirs and `--user-data-dir`) built the deck, opened window class `variant1` on native Wayland, launched the Python backend server, and window close exited rc 0. No tracked files changed.

## CPython compatibility and regression suites

- **CPython versions:** source `backend/.venv` is CPython **3.13.18**; frozen worker is CPython **3.13.15** (`958610ca…`, contract `103e3c04…`, manifest runtime `c837137d…`, 760 entries/367,913,154 bytes, live readiness probe reports 3.13.15). `pip check` clean; Linux lock validation (`requirements-linux-x86_64.lock`) 86 pins, no missing/mismatched/unexpected, 32/32 declared imports; `verify-backend-data.py` PASS.
- **Rust:** format checks pass; workspace strict Clippy 0 warnings; workspace tests 1,480 passed/0 failed/79 ignored; desktop four configs 768/779/729/740 passed with strict Clippy 0 warnings (all four include the new Linux tray tests); `variant1-workbench-files` 23/0 on btrfs and tmpfs; opt-ins `packaged_worker` 4/0, `browser_legacy` 1/0, `browser_shutdown` 1/0. The full workspace and desktop test runs used `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0` to avoid multi-hour debug-info relinks under 3.6 GiB RAM (same opt-level/debug assertions; source and lockfiles unchanged); Clippy and format checks used the default profile.
- **Python/backend:** unit tests 17 passed; delivery + real browser tests (`test_native_linux_appimage.py`, `test_native_linux_install.py`, `test_server_socket.py`, `test_native_external_browser.py`, `test_rust_host_managed_browser.py`, `test_rust_host_native_stage.py`) **35 passed, 1 skipped** (the darwin-only desktop-driver test); earlier delivery run without browser env 29 passed/7 skipped; pure CI-native-style subset (`test_inference_gateway_lifecycle.py`, `test_native_macos_install.py`) 12 passed/7 skipped. The full 2,003-test CI-native-style host subset was not run in this pass under the 3.6 GiB RAM limit; relevant host/browser/staging tests were run instead.
- **Known CPython limitation:** `Restore::Automatic` requires an exact CPython `3.13.15` patch match (the source `3.13.18` mismatch is preserved as a control); `Restore::Reviewed` works across `3.13.x`. This pass verified the frozen worker identity/contract/readiness and `packaged_worker` tests; the isolated 3.13.15 restore rehearsal remains documented from the 2026-12-18 combined-snapshot evidence.

## Reproducible commands

```sh
# Repository and isolated temp root
ROOT=<repo>; cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH" RUSTC="$HOME/.cargo/bin/rustc"
export TMPDIR=<lab-tmp> TMP=<lab-tmp> TEMP=<lab-tmp>
export CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=1

# 1. Build final Rust artifacts
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features bundled
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features smoke
cargo build --release --offline --manifest-path rust/desktop/Cargo.toml --features bundled,smoke
cargo build --release --locked --offline --bin variant1-host

# 2. Stage + verify + package (see AppImage packaging above); repeat for v1 synth prior tree.

# 3. Installer lifecycle against the final AppImages
backend/.venv/bin/python -IB scripts/install-linux-native.py install \
  --prefix <lifecycle-work>/prefix --xdg-data-home <lifecycle-work>/xdg --bin-dir <lifecycle-work>/bin \
  --appimage <delivery>/appimage-v1/<v1.AppImage> --sha256 <v1-sha> \
  --record <delivery>/appimage-v1/stage.json --host <lab>/prior-builds/bins-synth/variant1-host
# ... upgrade/rollback/recover/uninstall with --cancel-at / --interrupt-at hooks;
# the full scripted sequence and every command are recorded in lifecycle.json ("steps").

# 4. Live GUI verification on the final installed AppImage (Hyprland workspace 9, isolated profiles)
#    live-gui-verify-final.sh all        -> 86/86 (tray 56/56 + launches 30/30)
#    clipboard-picker-verify.sh          -> 23/23 (private headless Sway)

# 5. Full rollout and supplemental smoke
node scripts/test-native-rollout.js \
  --source <delivery>/bins/variant1-desktop-smoke \
  --bundled <delivery>/bins/variant1-desktop-bundled-smoke \
  --host <delivery>/bins/variant1-host \
  --worker <lab>/worker-stage/root/bin/variant1-worker \
  --settings --managed-browser --managed-browser-from "$ROOT" --project-files \
  --compare-profiles --verify-artifacts --out <delivery>/rollout
# --attachments / --changes runs: node scripts/test-rust-desktop.js --attachments --relaunch \
#   --captures <dir> (source: VARIANT1_NATIVE_BINARY + VARIANT1_RUST_HOST + VARIANT1_RUST_HOST_MODE=native;
#   moved: --bundled with VARIANT1_NATIVE_BINARY=<staged>/variant1-desktop; add --abrupt for abrupt exit)

# 6. Rust + Python regressions
cargo fmt --all -- --check && cargo fmt --manifest-path rust/desktop/Cargo.toml -- --check
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace --no-fail-fast
for f in default smoke bundled bundled,smoke; do
  flags=(--offline --manifest-path rust/desktop/Cargo.toml)
  [ "$f" != default ] && flags+=(--features "$f")
  cargo clippy "${flags[@]}" --all-targets -- -D warnings
  cargo test "${flags[@]}" --no-fail-fast
done
VARIANT1_RUST_HOST=<delivery>/bins/variant1-host \
VARIANT1_RUST_TEST_WORKER=<lab>/worker-stage/root/bin/variant1-worker \
VARIANT1_RUST_TEST_BROWSER=1 VARIANT1_BROWSER_NATIVE_TEST=1 \
PLAYWRIGHT_BROWSERS_PATH=<delivery>/pw-browsers-run \
VARIANT1_BROWSER_TEST_CHROME=<delivery>/pw-browsers-run/chromium-1228/chrome-linux64/chrome \
backend/.venv/bin/python -IB -m pytest -p no:cacheprovider -q \
  backend/tests/test_native_linux_appimage.py backend/tests/test_native_linux_install.py \
  backend/tests/test_server_socket.py backend/tests/test_native_external_browser.py \
  backend/tests/test_rust_host_managed_browser.py backend/tests/test_rust_host_native_stage.py
```

## Remaining limitations and blockers

- **Release gaps:** no publisher signing, no release feed / automatic updater, no unattended interrupted-update recovery (recovery is explicit via `install-linux-native.py recover`; interruption hooks are test-only), and no CI/release workflow wiring for `package-linux-appimage.py` or `install-linux-native.py`. `package.json` and `.github/workflows/ci.yml` still package Electron only; no `.deb`, `.rpm` or Flatpak; `appimagetool` is an external build input.
- **Desktop integration scope:** `.desktop` entry, icons and launcher symlink are installed/verified; no login-item/autostart toggle or `/usr/bin` symlink.
- **Tray scope:** opt-in per launch through Settings; unavailable in trial profiles by design; verified live on Quickshell `0.3.2` only (spec-compliant SNI + dbusmenu).
- **Native desktop control / embedded browser:** `browser.rs` (WebKit) remains macOS-only; `bin/cua-driver` stages/verifies (`0.57.0`) while native desktop-control action sessions remain macOS-only.
- **Runtime caveats:** agent-patch xattr/ACL boundaries (cross-owner uid/gid, privileged attributes, setuid/setgid) remain outside unprivileged parity; PDF fallback font prerequisites and exact CPython `3.13.15` automatic-restore matching remain as documented in the main guide; the full 2,003-test CI-native host subset and live cloud/provider accounts/microphone/package signing/non-Arch X11-only environments were not exercised in this pass.
- **Environment:** measured on Omarchy 4.6.1 / Arch x86_64, Hyprland 0.57.2 Wayland + XWayland `:0`, Quickshell 0.3.2, 3.6 GiB RAM + swap, `btrfs`; all staging/temp paths redirected off the small `/tmp` tmpfs. Hyprland workspace 9 was used for GUI runs and restored; user profiles and real clipboard were untouched.

## Evidence index

- [builds.json](builds.json) — code commit/toolchain, binaries, scripts, staged tree, AppImage v1/v2 receipts.
- [lifecycle.json](lifecycle.json) — every installer step/result (cancels, crash points, recovery, upgrades, rollback, launches, uninstall).
- [desktop.json](desktop.json) — live tray/launch checks, tray icon fix, clipboard/picker checks, npm/Electron launch results, script hashes.
- [rollout.json](rollout.json) — 76-run/332-capture rollout report.
- [supplemental.json](supplemental.json) — 8-run attachments/changes results.
- [rust.json](rust.json) — format, Clippy, workspace/desktop/opt-in test counts and logs.
- [backend.json](backend.json) — CPython/worker checks, unit tests, delivery+browser pytest, launcher setup checks.
- Images: [tray-drawer-v1.png](tray-drawer-v1.png), [tray-bar-v1.png](tray-bar-v1.png), [clipboard-attachments.png](clipboard-attachments.png).
