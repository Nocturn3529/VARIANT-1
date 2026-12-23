# Windows x64 follow-up · 18 December 2026

[Back to the Windows qualification guide](../../WINDOWS_NATIVE_QUALIFICATION.md) · [Builds](builds.json) · [Rust](rust.json) · [Backend](backend.json) · [Desktop](desktop.json) · [Handoffs](handoff.json)

**Recommendation for Red and the migration owners**

Keep the current launch default. The Windows fixes and the private integration have been exercised on Windows. The team still needs a delivery plan that protects verified browser files from runtime writes and covers unattended installation and recovery. The following results describe local runs with synthetic providers and disposable data. The full Python regression totals from 16 December belong to their earlier builds.

## Which code ran

| Source | Git identity |
|---|---|
| Previously reviewed Windows head | `c50ba9d7bc286bca8d51e05e6ad8a040398abc52` |
| PR #31 at fetch | `e7f3bcfef73ddce258bed2372abfa50e30808dab` |
| Windows code and tests on PR #32 | `d39ee46c9e37867c7a76890e309ace3c2e56b4ce` |
| Windows tree before this documentation update | `ae6784acd15ef3ba0632acbee3642022fd422d5b` |
| Combined tree tested privately | `62b4bd1fd12ed3d6cda3a6c90bc4ac821ca2d698` |
| Common ancestor | `8ae702c2ce9b476907583cdd57c2934524b6b604` |

The current PR #31 head and `b5059e39` have the same tree, `9d3e586ae922ae650a6fcc0cde254635ab8dbbd0`. A private `git merge-tree --write-tree` result combined that tree with the Windows code. The lab exported and verified all 3,098 Git blobs. The production and smoke executables below came from that export. The private combined tree excludes the later Linux changes. The PR remains based on the migration branch.

### Build identity

| Component | SHA-256 |
|---|---|
| Release host | `2f8b471bca18b81217013a4175a0d3a30d38fbcb2f73d0e2a84324baa795b0ae` |
| Production desktop, bundled | `a62c36a7c7cee69369def57c343859958a4f9b2cbbf5ff7439314f6adaad4879` |
| Frozen CPython worker | `d7ebf102d8adf991b34624c4f0eda4c0d4489e0929b847183f0b566e8828ba1e` |
| Worker manifest file | `79b0977f5317d8ea6aec03d39bc4005de2b28b3b24b2bec45bfa5cc25f21bdf5` |
| Worker source contract | `103e3c0453690ff0ef2441130511c2949f8cc748b42880124ff7a748adc93d13` |
| Worker runtime | `865961b5002509a552157228f53cd1ea3778f9577ee7b2960753231d7cb428c2` |
| Lean installation | `365441b87f0e1aac3d2eb9edcfd02139973cabb468688252ee6edcc585dc79e5` |
| Installation with Chromium and desktop driver | `f5ccc5d9ef18eaf932b108d110495bff3822a4813bdd83476da065adbddcf991` |

The 29 source inputs on PR #31 alone yield contract `6bb5a91dc8bbaee9817753d02d29d64fc3aaf57141f7ee88b4880b195723790b`. A retained worker matching that contract was refused before publication with `worker_unverified`. The lab built the matching worker from the combined tree with CPython 3.13.15, the two build locks and PyInstaller 6.20.0. The selected host accepted it. The checks compared its binary, manifest, contract and runtime with the staging and relocation records. The internal installation check reports component hashes. The independent external verifier also checks the entire tree. An initial lab comparison incorrectly requested a tree hash from the internal check. The retained records passed when checked against their respective schemas.

Use [the worker build procedure](../../NATIVE_WORKER.md) on the exact integration source when reproducing this run. Match the independently recorded host, worker and manifest before staging. A matching app version alone is insufficient.

## Focused regressions before integration

- **Attachment picker.** The only change to `ui/attachments.rs` guards the refusal-message check with `#[cfg(any(target_os = "linux", windows, test))]`. Adding files stays unconditional. The non-test Windows binary check and 13 attachment tests passed. The Windows toolchain has only the MSVC x64 target. Red supplied the macOS reproduction and fix result. This run makes no new macOS build claim.
- **File identity.** File signatures, directory review identities and journal serialization retain the complete 128-bit Windows ID. The desktop preview now accepts the entire unsigned range. A legacy volume can match only after checking the same full, 64-bit-representable file ID against the current open file and its legacy identity. A different upper half blocks recovery even when the remaining metadata and content match. Ten file unit tests, 17 file integration tests, six broker review tests, two Python interoperability tests and 17 desktop review tests passed. Coverage included reads, grep, changed files, patches, interrupted publication, a Python-authored journal and decimal IDs through `u128::MAX`.
- **Synthetic wide IDs.** This machine had NTFS drives and no ReFS volume. Tests compared two synthetic IDs with equal low halves. In a separate lab copy, a single injected statement set bit 127 after the OS query and before the production conversion. All 17 ordinary file and six review cases passed with the synthetic high bit. Two Python interoperability cases were excluded from the injected run and passed separately on genuine NTFS IDs. An initial run of the synthetic broker tests without the local Python environment returned early. Its result is excluded. The repeat used a verified virtual environment. The bit injection is absent from the PR and all combined builds.
- **WebSocket shutdown.** A pre-fix probe on Uvicorn 0.27.0 and two missing-module cases exposed the unavailable SansIO import. The adapter now uses Uvicorn's selected class and customizes shutdown only when that class is the loaded SansIO implementation. The offline sweep covered 455 compatible combinations from 52 Uvicorn versions and nine websockets versions. It included 189 combinations before Uvicorn 0.35 and the pinned 0.50.0. Dependency metadata excluded a further 13 pairs. Every selected pair returned 1012 for an open socket and 1000 when close was already pending. A preliminary probe used a client attribute absent in websockets 14.0. The corrected probe checked the received close frame and passed the full sweep.
- **Folder replacement.** The candidate is verified before a real accept or cancel callback. A declined installation left the original and staged directories in place and created no backup. With a populated profile, a separate process exited after moving the live folder aside. The old folder was verified before recovery. The restored app reopened its prior chat and rejected a duplicate. A synthetic browser log exercised the changed-tree case. Focused rehearsals used the retained `winrel4` binaries and the new fixture. The combined rehearsals below used the new binaries.

## Combined integration results

The build used the local Windows x64 MSVC toolchain, locked offline Cargo dependencies, CPython 3.13.15 and isolated data roots. The private source environment passed `pip check` and the data import checks. Every executable hash is listed in [builds.json](builds.json).

| Check | Passed | Failed | Skips or limits |
|---|---:|---:|---|
| Rust workspace | 1,393 | 0 | 79 ignored in the default run |
| Rust opt-ins | 68 | 0 | 11 child entry points excluded |
| Desktop default | 736 | 0 | None |
| Desktop smoke | 747 | 0 | None |
| Desktop bundled | 714 | 0 | None |
| Desktop bundled and smoke | 725 | 0 | None |
| Scoped Python backend and worker | 129 | 0 | 8 platform skips |
| Production starts and activation | 6 | 0 | Three modes, two launches each |
| Host and package handoffs | 6 | 0 | Two layouts, three destinations |
| Manual replacement | 14 per pair | 0 | Two verified build pairs |
| Standard graphical scenarios | 76 | 0 | 332 images |
| Additional graphical scenarios | 16 | 0 | 92 images |

The counts overlap. The four desktop configurations represent 2,922 passing executions. Strict Clippy used `--all-targets -- -D warnings` on the workspace and each desktop configuration. The release build emitted import-library messages and the existing desktop-control manifest warning for `tempfile`. Rust counts use the last result per test binary to avoid adding its own subprocess output. The default run used one test thread. The opt-in pass selected the ignored tests with the matching frozen worker, Python, Playwright root and a separate relocated Chromium bundle. Eleven entry points are subprocess fixtures for parent tests. The two runs share the same combined source. The [Rust record](rust.json) includes each focused test name, skip reasons and the SHA-256 of each primary log.

### Six Windows cases from the macOS review

The first column of results comes from the committed Windows branch with the earlier verified host when needed. The second uses the private combined build. Both runs verified the exact pytest IDs.

| Test under `backend/tests` | Windows | Combined |
|---|---|---|
| `test_kernel_runtime.py::test_kernel_child_process_ceiling_is_opt_in_and_shutdown_owns_children[8]` | Pass | Pass |
| `test_kernel_runtime.py::test_kernel_child_process_ceiling_is_opt_in_and_shutdown_owns_children[None]` | Pass | Pass |
| `test_kernel_runtime.py::test_kernel_launcher_is_owned_before_interpreter_starts` | Pass | Pass |
| `test_kernel_runtime.py::test_shutdown_kills_kernel_grandchild` | Pass | Pass |
| `test_production_desktop.py::test_idle_desktop_accepts_only_its_own_system_console` | Pass | Pass |
| `test_rust_host_source_worker.py::test_source_probe_matches_extended_backend_to_the_exact_environment` | Pass | Pass |

All six and the 30 adapter cases passed together on the Windows branch. The combined run covered 137 unique test IDs across source workers, adapter startup and shutdown, file changes, worker selection and packaging, frozen executable identity and kernel supervision. Its eight skips were two POSIX process contracts, two Windows symlink privilege cases, one Unix-link setup, one Unix frozen worker case, one macOS packaging transform and one process-start case that uses a different Windows implementation. The 267 observed backend process identities exited. [The ledger](backend.json) identifies each selection and the compatibility sweep. The full 7,585-test Python suites were not repeated on this tree.

### Desktop and Git

The standard run covered 38 source and 38 relocated cases. All 72 interactive results used the current `chatActions: false` and `workspaceAccount: false` fields. The remaining four were offline comparisons and artifact checks. The separate matrix repeated four scenarios in both layouts with normal and forced exits, each followed by a reopen. All four `--chat-actions` cases recorded `chatActions: true`, two chats, two turns and five images including Agents and the empty queue. The obsolete `detailsWindow` field was absent. The `--changes --linked-worktree` and ordinary `--changes` cases kept their distinct flags and Git receipts.

The independent verifier paired the standard report `0f521e31b4444db1587f85c4e710770200e57098dc3a216eecae0de568096945` with the production handoff `e5323e7338ba5dc7aa5377edd99b67c9c8729de0f24be139a7c09e13da257191`. The host, frozen worker, runtime, contract and browser payload match. The desktop executable and full tree hashes differ as expected between production and smoke. The standard and additional graphical runs used an identical smoke package. The lab rehashed all 424 captures.

[Agents dialog](agents.png) · [Staged change in a linked worktree](staged.png) · [Unsaved draft after an external change](conflict.png)

Windows refused both create-only attempts to isolate a new clipboard station (errors 5 and 183). There were zero clipboard calls and zero station switches. Image paste was exercised through egui in the focused composer and the fixtures verified attachment removal. Physical Ctrl+V remains unverified.

**Git for Windows 2.54.0.windows.1** was observed at `C:\Program Files\Git\mingw64\bin\git.exe`. Only that system layout was exercised. Per-user, portable, alternate-drive and 32-bit layouts remain unverified. The production desktop used local disposable repositories on NTFS. Git's index used LF and the worktree files used CRLF. Review left the original indexes, file identities, working files and parent worktree unchanged.

| Layout and line-ending rule | Clean | One line edited, Git | Production Review |
|---|---|---|---|
| Regular repository, `.gitattributes` with `text eol=crlf` | [Clean](regular-clean.jpeg) | +1/−1 | [+1/−1](regular-patch.jpeg) |
| Linked worktree, same attributes | Clean | +1/−1 | [+1/−1](linked-patch.jpeg) |
| Regular repository, local `core.autocrlf=true` only | Clean | +1/−1 | [+2/−2](config-patch.jpeg) |

**Open Git issue.** In the third case, Review listed the correct modified file but also redrew the unchanged first line. The independent private-index command produced the same difference. Review isolates Git configuration. The config-only case remains a manual discrepancy outside the 92 passing scenarios. Repository attributes gave matching diffs in the two tested layouts. No Git setting was changed outside disposable fixtures.

The standard and supplemental scenarios used synthetic data. Their screenshots are counted separately from the manual production comparison. The desktop audit found no survivors among 1,249 process identities across 24 phases.

### Handoff and rollback

The production checks exercised a regular profile, an isolated trial and implicit first use. Each launch verified a second invocation, the original owner, refusal of the wrong mode and host shutdown. Source and relocated builds returned to Python, the previous native host and the previous full package. Each retained six messages, rejected five duplicate tickets and ran the intended cell once. The previous package also executed its own rollback action once. All 144 observed process identities exited.

The manual ZIP tests ran with the actual predecessor `33bb6af5f76c13ba6b0acae080ffed314b78ccbf` and the private version variant `0.1.1-preview.3.winlab.1` described in the [original report](../../WINDOWS_NATIVE_QUALIFICATION.md#manual-replacement-and-recovery). The real predecessor and candidate both report preview.4. The second fixture checks a version change only. The verified predecessor and candidate were kept outside the live and working folders.

- Cancellation occurred after verification. No backup was created, the live and staged directories retained their identities, and both trees still verified.
- A child exited with code 23 after moving the old app and before promoting the replacement. The stopped old profile contained a conversation, a cell effect and a granted artifact. The reverified previous app reopened the profile. Its two messages, five objects and five grants survived. The inspector matched one settlement, one budget charge, one budget event, one tool admission and one outcome. A conflicting duplicate was rejected. The marker remained one byte and provider calls stayed at two.
- The normal promotion and rollback rehearsal still passed separately. The retained original profile and backup stayed unchanged. Both the candidate and the restored worker executed their action once. The two manual runs accounted for 61 and 49 process identities respectively, with zero survivors.

The existing [shared handoff](../../../backend/tests/test_rust_host_release_handoff.py) function `rehearse()` remains unchanged. Its syntax tree and the Linux caller at `57b97af700c6b81a6a9b93252dc26b5bfbb63ef1` were compared without running Linux code. **Linux needs no hook change for existing tests.** To add the same populated interruption check, Linux can opt into `rehearse_interrupted_install(home, package, inspector, interrupt_and_restore)`. Provide the old live package, a separately trusted current inspector and a callback that interrupts the swap and restores the verified previous package. The helper supplies the service, seeded profile, effect check, reopened session and receipt comparison.

### Return to a verified folder

The original 16 December Chromium log incident remains in the previous evidence. This follow-up deliberately created a synthetic `debug.log` beside the headless shell **only in a disposable writable copy**. The verifier returned `managed_browser_unverified`. The harness restored the verified previous folder and refused to promote the modified candidate a second time. It kept the diagnostic bytes intact through the rejection. The original application trees independently verified afterward. The opt-in suite exercised the 109-unit browser root, managed download and installed runtime checks. The external verifier reported the same tree and produced identical output bytes before and after the run. The Windows download fixture continues to use its 20-second click setting. Standard application timeouts remain unchanged. No claim is made about longer profile roots, physical device permissions, a signed installer or live provider accounts.

For a manual return in an isolated rehearsal, use the following procedure.

1. Stop the app, host and owned workers. Preserve the stopped profile, the affected installation and the original external records. Leave the diagnostic file in the affected copy.
2. Use a trusted inspector outside those folders. Match the previous package against its original host, desktop and tree hashes. If the previous package fails verification, stop and obtain a new verified copy.
3. Move the affected folder intact to an unused location. Move the verified previous folder back to the live path. Recheck that exact location against the original record before launching.
4. Compare a stopped copy of the profile with the retained backup. For older builds with the Windows lock limitation, use the separately pinned current inspector for profile comparison. Open a disposable compatible copy, check history and grants, and verify receipts before repeating any action.

A folder swap leaves a period without a live application. This rehearsal provides no native setup registration, signing, notification, automatic repair, update feed or unattended recovery. The strict verifier continues to cover browser files. A writable install remains exposed to another diagnostic-file change. No machine-wide permission changes, release publication, launch-default changes or changes to installed applications were used.
