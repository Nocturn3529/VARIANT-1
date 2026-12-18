# Linux x64 follow-up · 18 December 2026

[Back to the Linux qualification guide](../../LINUX_NATIVE_QUALIFICATION.md) · [Builds](builds.json) · [Rust](rust.json) · [Backend](backend.json) · [Desktop](desktop.json) · [Handoffs](handoff.json)

**Recommendation for Red and the migration owners**

Keep the current Linux launch default (`npm start` → Electron + Python). All five Linux follow-up review items and the private `#31 + #32 + #33` integration have been implemented and verified on Omarchy Linux 4.6.1 `x86_64` using disposable profiles, synthetic data, and local loopback providers. Linux native installer packaging (`.deb` / `.rpm` / `AppImage` / Flatpak), `.desktop` / login-item integration, release feeds, automatic update delivery, unattended recovery, Linux system tray, and native desktop-control action sessions remain unbuilt and separate from this manual folder-replacement rehearsal.

## Which code ran

| Source | Git identity |
|---|---|
| Previously reviewed Linux head | `57b97af700c6b81a6a9b93252dc26b5bfbb63ef1` |
| PR #31 at fetch (`b5059e39` + CI commit) | `e7f3bcfef73ddce258bed2372abfa50e30808dab` (tree `9d3e586ae922ae650a6fcc0cde254635ab8dbbd0`) |
| Updated PR #32 base tested | `b69c3262da4af845138afd08e2ce5ef36729a62b` (previous base `c50ba9d7bc286bca8d51e05e6ad8a040398abc52`) |
| Linux branch code head before this doc refresh | `328262ead5eace5da9d99edecaebacc2c079f608` (tree `fc5c08e67a1e0abf5b6ded88a1a57e0882a57425`) |
| Private combined `#31 + #32 + #33` tree tested | `b6aa4d4c656ae5e7e14563ae0faeaba1d656d87a` (3,126 / 3,126 exported Git blobs verified) |
| Common ancestor | `8ae702c2ce9b476907583cdd57c2934524b6b604` |

`antigravity/linux-verification` preserves all previously pushed history (no force-push) and merges updated PR #32 (`b69c326`) cleanly with zero conflicts, including auto-merging `rust/runtime/src/files/disk.rs`. The private combined snapshot (`b6aa4d4c`) merged `328262e` with `e7f3bcf` (`git merge-tree --write-tree`) with zero conflicts outside the repository.

## Review items 1–4 implemented and verified

1. **Single monotonic 35-second capture deadline (`backend/tests/test_native_external_browser.py`):**
   - Replaced the open-ended per-frame `ws.recv(timeout=35)` loop with `wait_settled(ws, run_id, *, timeout=35.0, clock=time.monotonic)` computing a single `deadline = clock() + timeout`, passing shrinking `remaining = deadline - clock()` timeouts, rejecting `browser:host:command` immediately, and requiring `run:settled` for the exact `run_id`.
   - Moved the live browser skip condition from module `pytestmark` to `@requires_native_browser` on the two live browser tests so the 6 fake-clock/fake-socket unit tests (periodic unrelated frames, wrong-run settlement, immediate `browser:host:command` rejection, 35s deadline exhaustion at `5.0s`/`6.5s`, socket timeout) run in both standard (**6 passed, 2 skipped**) and expanded (**8 passed, 0 failed**) pytest.
2. **Byte-deterministic PAX `.tar.gz` archives (`scripts/test-native-linux-install.py::make_archive`, `backend/tests/test_native_linux_install.py`):**
   - Replaced `tarfile.open(..., "x:gz")` with `archive_path.open("xb")` (preserving `O_EXCL` / `FileExistsError`) + `gzip.GzipFile(filename="", mode="wb", compresslevel=1, fileobj=raw_stream, mtime=0)` + `tarfile.open(fileobj=gz_stream, mode="w|", format=tarfile.PAX_FORMAT)`, retaining sorted paths, deterministic PAX metadata (`uid=0`, `gid=0`, `uname=""`, `gname=""`, `mtime=0`), normalized modes, relative symlink checks, and all existing `unpack()` verification checks.
   - Added `backend/tests/test_native_linux_install.py` (**3/3 passed**): verifies equal digests & bytes across different patched `time.time` clocks and output filenames, zero RFC 1952 `MTIME` and cleared `FNAME` flag, `FileExistsError` on overwrite, real `unpack()` extraction with symlink/mode preservation, and `renameat2(RENAME_NOREPLACE)` / interrupted move recovery.
   - **Historical differing hashes preserved:** The four pre-fix differing digests (`3a46d492...`, `09972f20...`, `4a7e495c...`, `ed4223bd...`) remain preserved verbatim in [../handoff.json](../handoff.json) and recorded under `historical_pre_fix_differing_archive_hashes` in [handoff.json](handoff.json).
   - **Verified identical live digests:** Across separate `prior` and `synth` runs at different wall-clock times, `candidate-linrel2-b69c326` produced byte-identical `f92e998f62947ff561833b66a8ea36fc9186c8d0252cdbde8730e3de0023aa89` (`216,331,519` B), and `candidate-combined` produced byte-identical `0eb752f8513db4956193fd727f56b9634122916dd5b7c4085c4b69072bd90a6e` (`216,734,884` B).
3. **Separate populated cancellation, interrupted promotion, clean rollback, and interrupted return (`scripts/test-native-linux-install.py`):**
   - Kept `backend/tests/test_rust_host_release_handoff.py` untouched (Windows-owned) and reused Windows's shared `rehearse_interrupted_install` hook directly once `b69c326` was merged.
   - Kept all required CLI options (`--previous-{app,host,record,host-sha256,tree-sha256}`, `--candidate-{app,host,record,host-sha256,tree-sha256}`, `--out`, `--with-handoff`) and kept manual folder replacement distinct from an installed updater (`manual_folder_replacement: true`, `installed_updater: false`, `update_feed: false`, `gui: false`).
   - Proved **four separate populated-profile scenarios** on both `prior` (`same_version: true`) and `synth` (`same_version: false`) for both `328262e` and combined `b6aa4d4c`:
     - `cancellation_populated`: populated profile (`1` turn + CAS artifact) byte-identical before/after cancelling before prepare and before replacement; reopened chat intact, duplicate `"initial"` rejected, `0` extra provider calls.
     - `interrupted_promotion` (via shared `rehearse_interrupted_install`): abrupt child `os._exit(23)` after moving `live -> backup`, `live` absent, explicit `backup -> live` recovery, reopened chat (`2` messages, `1` cell execution, `1` rejected duplicate, receipts `1/1/1/1/1`, `5` retained objects / `5` grants, `backup_unchanged: true`).
     - `clean_rollback` / `data`: clean upgrade + clean rollback (`3` turns / `6` messages, `5` rejected duplicates, receipts `2/2/2/1/1`, `1+1` cell executions, `5` retained objects / `5` grants, unchanged original & backup).
     - `interrupted_return`: abrupt child `os._exit(23)` mid-rollback after moving `live -> returned`, `live` absent, before/after snapshots of `Previous profile Ω`, `Working copy 東京`, and `Before rollback` byte-identical across interruption and operator recovery (`backup -> live`), followed by full restored prior host & worker verification (`3` turns / `6` messages, `5` rejected duplicates, receipts `2/2/2/1/1`, `1+1` cell executions, `5` retained objects / `5` grants, unchanged original & backup).
4. **Linux runtime agent-patch xattr & POSIX ACL preservation (`rust/runtime/src/files/disk/linux_xattr.rs`, `rust/runtime/src/files/disk.rs`, `rust/runtime/tests/files.rs`):**
   - Added a strictly Linux-only 5-line hook in `disk.rs::preserve()` (zero macOS/Windows edits) calling `linux_xattr::preserve()`.
   - Empirically verified on Linux `7.3.6` across both `btrfs` and `tmpfs`: `flistxattr`/`fgetxattr`/`fsetxattr`/`fremovexattr` succeed on `disk::create()`'s `O_WRONLY | O_EXCL` descriptors; `fchmod` + `fsetxattr` do not alter `mtime`; and because Linux kernel `user_xattr_permission` rejects `user.*` writes with `EACCES` on `0o400` read-only inodes while `fchmod` mutates `ACL_MASK`, `linux_xattr::preserve()` temporarily adds `0o200` only when non-ACL writes/removals are needed, restores the exact target mode, and applies `system.posix_acl_access` last.
   - Strips unintended inherited parent default ACLs when the source has no ACL, treats `ENOTSUP`/`EOPNOTSUPP`/`ENOSYS` on the source filesystem as a clean no-op while failing closed if the destination cannot preserve source xattrs/ACLs, refuses `security.capability` / `security.ima` / `security.evm` with `PermissionDenied`, and verifies final attributes and mode on both FDs.
   - Passed `linux_xattr` unit tests (`3/3`) and `variant1-runtime --test files` (**21 passed, 0 failed, 2 ignored**) on **both `btrfs` and `tmpfs`**, covering `0o751` and `0o400` files with `user.*` xattrs (empty + UTF-8) and `system.posix_acl_access` across replacement commit, cancellation rollback, and crash-recovery (`Files::recover_patches`) rollback.
   - **Explicit unprivileged boundary (not claimed as parity):** Cross-owner `uid`/`gid` changes, `trusted.*` / privileged `security.*` attributes, and cross-owner setuid/setgid (`0o6000`) bits require system privileges and remain outside unprivileged agent-patch preservation.

## Verification summary (`328262e` branch & private combined `b6aa4d4c`)

| Check | `linrel2` / Branch `328262e` (merged `#32 b69c326`) | Private combined `#31 + #32 + #33` (`b6aa4d4c`) |
|---|---|---|
| `cargo fmt --all -- --check` | PASS (`rust/desktop`: same 6 pre-existing `compare*` files) | PASS (`rust/desktop`: same 6 pre-existing `compare*` files) |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS (`0` warnings) | PASS (`0` warnings) |
| `cargo native --check` | PASS (`linrel2`) | PASS |
| Rust workspace tests | `1,480` passed, `0` failed, `79` ignored (`linrel2`); `files::` `10/0` (`27b6731`) | Targeted `files` `21/0` + `workbench-files` `23/0` on `btrfs` & `tmpfs` |
| Rust desktop 4 configs (`default` / `smoke` / `bundled,smoke` / `bundled`) | All 4 strict Clippy + release + unit: **732 / 743 / 704 / 693** passed, `0` failed | All 4 strict Clippy + release + unit (`b5059e3`): **760 / 771 / 732 / 721** passed, `0` failed (**2,984** total) |
| Rust opt-ins (`--ignored`) + `3.13.15` control | **68** passed + `1` `3.13.18` mismatch control + **1/1** isolated `3.13.15` restore (`0` B browser/stage diff) | **68** passed + `1` `3.13.18` mismatch control + **1/1** isolated `3.13.15` restore (`0` B browser/stage diff) |
| Rebuilt frozen CPython `3.13.15` worker | Contract `103e3c04...` (`958610ca...`) | Rebuilt from combined sources: `958610ca...`, manifest `381692ec...`, contract `103e3c04...`, runtime `70da12d9...`; prior `#31` worker (`6bb5a91d...`) rejected (`worker_unverified`) |
| Python targeted standard / expanded (18 modules) | Std **55/0** (`2` skipped); Exp **207/0** (`7` OS skips) | Std **55/0** (`2` skipped); Exp **207/0** (`7` OS skips); frozen worker identity **1/1**; browser trees unchanged |
| Graphical desktop (`test-native-rollout.js`, Wayland/XWayland, `--chat-actions`) | Baseline/linrel1 `76/76` + `15/15` in parent report | Wayland (`xwayland: false`) & XWayland (`xwayland: true`) PASS; **76/76** rollout (`332` PNGs); **6/6** supplemental (`source`/`bundled` `--chat-actions`, `--changes`, `--attachments`, `30` PNGs) |
| 6-way production startup & handoff (`test-native-handoff.py`) + `verify-native-rollout.js` | **6/6** handoffs, **6/6** starts, **6/6** second-launch, first-launch PASS (`02ad6c20...`) | **6/6** handoffs, **6/6** starts, **6/6** second-launch, first-launch PASS (`7a8b81ba...`); `verify-native-rollout.js --target linux-x86_64` PASS |
| Manual PAX `.tar.gz` replacement & 4-proof rollback (`prior` & `synth`) | **15/15** + 4/4 proofs on both; equal `archive_sha256` `f92e998f...` | **15/15** + 4/4 proofs on both; equal `archive_sha256` `0eb752f8...` |

### Combined `--chat-actions` captures (`b5059e3` bundled desktop)

![Combined bundled chat actions — Agents dialog](agents.png)

![Combined bundled chat actions — Empty message queue dialog](empty-queue.png)

## PDF/font prerequisites and remaining Linux gaps

- **PDF/font prerequisites:** `rust/runtime/src/artifact_tools/publication/fonts.rs` embeds CJK/Korean faces (`Variant1CJK*.ttf`) and reads up to four fixed system TrueType (`glyf`, subsettable/embeddable, ≤ 32 MiB) fallback faces without runtime Fontconfig queries. On Omarchy/Arch, `noto-fonts 1:2026.12.01-1` satisfies both Latin/Greek/Cyrillic (`/usr/share/fonts/noto/NotoSans-{Regular,Bold}.ttf`) and Devanagari (`/usr/share/fonts/noto/NotoSansDevanagari-{Regular,Bold}.ttf`). Other distros should install `fonts-dejavu-core` + `fonts-noto-core` (Debian/Ubuntu) or `dejavu-sans-fonts` + `google-noto-sans-fonts` + `google-noto-sans-devanagari-fonts` (Fedora/RHEL). Hosts lacking all listed fallback fonts fail closed on non-CJK/Latin Unicode glyphs.
- **Desktop integration & release gaps (default switch remains on hold):** No native Linux installer/package (`.deb`, `.rpm`, `AppImage`, Flatpak), no `.desktop` entry / icon theme / `/usr/bin` symlink / login-item autostart registration, no release feed / publisher signing / automatic updater / unattended interrupted-update recovery, no Linux system tray (`tray.rs` is macOS/Windows only), no embedded WebKit browser panel (macOS-only), native desktop-control action sessions remain macOS-only (`cua-driver 0.57.0` stages and verifies only), unprivileged agent patches do not forge cross-owner `uid`/`gid` or privileged `trusted.*`/`security.*`/`0o6000` metadata, `Restore::Automatic` requires an exact CPython `3.13.15` patch match (`Restore::Reviewed` works across `3.13.x`), and live cloud accounts, hardware microphone/dictation, interactive pointer click inside the headless Sway file modal (`seat0` has no pointer), and non-Arch / pure-X11 environments remain outside disposable fixture coverage.
