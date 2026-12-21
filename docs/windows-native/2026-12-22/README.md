# Windows browser qualification · 22 December 2026

[PR #34](https://github.com/Nocturn3529/VARIANT-1/pull/34) adds a visible browser for the person using the Windows desktop and shortens temporary paths for the agent's source Chromium sessions. The host still uses Playwright for agent browsing. The two browsers share neither tabs nor authorization. See the [desktop controls](../../NATIVE_DESKTOP.md#browse-in-a-windows-chat).

| Tested input | Git identity |
| --- | --- |
| Original Windows delivery | `aa1389c237b406b00bba59ec731078ef1c07254c` |
| Managed source fix | `9dda57eabb40104f1c0f1fbf26e326e92d76f07b` |
| Desktop, smoke harness and remaining production files | `61b544bf48730c472c551709f196948ca85b97c1` |
| Tested tree | `ce7cce88f6e54947f726a78d1acc1af4df545e95` |
| Follow-up for the test runner's live log only | `98892790dd2c15724f56cf9b3bd7a8b6c7d7a429` |

## Results

| Local Windows x64 checks | Passed |
| --- | ---: |
| Browser runtime | 63 unit, 8 managed integration, 4 delayed-transfer |
| Release-host Python checks | 128 distinct cases in 21 modules |
| Desktop default / bundled | 756 / 734 |
| Desktop smoke / bundled smoke | 767 / 745 |
| Node | Launch selection, 8 setup and 13 rollout |
| Graphical release matrix | 11 cases, 56 captures, 188 observed process identities, zero survivors |

Strict Clippy passed on the runtime and all four desktop configurations. The [desktop and Node receipts](tests.json) record 3,002 desktop test executions across the four overlapping configurations, zero failures and zero skips. The 10 isolated file-output checks also ran inside the desktop suites. The [release GUI matrix](desktop.json) covers the new panel, managed browser review, chat windows, chat actions and regular and linked Git projects. These focused runs did not repeat the full legacy backend or full 76-case rollout.

The local, unsigned MSI `0.1.105` contains the same `0.1.1-preview.4` application version and CPython worker contract as the [previous installer](../2026-12-21/README.md). Its SHA-256 is `6c07b9de40e459be80fa8daa1df9d4ce8d22ae561d3ab7290a754720ff9b923e`. All 1,986 extracted application files passed full-tree verification against the independent host. [Build identities](build.json) include the worker manifest, executables, installer and verification report. This run opened the relocated production payload. It did not register the new MSI or repeat the earlier installer lifecycle.

## Managed downloads

The source driver used to create its scratch directory under the long per-chat runtime path. At a 109-unit root, Chromium cancelled downloads early even with an extended timeout. The [driver change](../../../rust/runtime/src/browser/transport.rs) creates a fresh short-lived directory under the profile's browser root. It leaves the chat data directory and access checks in place. Only the installed browser path makes a verified private executable copy. No hash exclusions or action retries were added.

The release host with a real CPython worker and a loopback page reproduced the failure on the prior host and verified the fix at the same profile depth. The page delivered 65,536 bytes, waited seven seconds and delivered another 65,536 bytes. Each case used a separate action and had exactly one click event and one GET.

| Source launch at 109 UTF-16 units | Driver path | Default budget | Extended budget |
| --- | ---: | --- | --- |
| Prior host | 219 | Uncertain after 133 ms | Uncertain after 1,081 ms |
| Updated host | 139 | Uncertain after 6,034 ms, no published file | Exact 131,072 bytes after 7,240 ms |

The default result is intentional. The action deadline expires before a seven-second transfer can finish, so the host records `unknown_effect`. Extending the budget before a new action allows completion. A 110-unit root still exceeds the existing cache-directory bound. Both hosts refused to start the browser there. The host exposes an uncertain receipt in that case too.

Two live managed chats used distinct worker processes and private 139-unit directories on the same origin. Each saw only its own cookie. Closing one left the other usable. All observed processes exited. [Backend evidence](backend.json) records the separate runtime, application and ownership results.

On the relocated build the default action stopped at 6,086 ms with no published file. The longer budget delivered the full attachment in 7,903 ms. The before and after inspection reports matched byte for byte. The writable developer browser still produced a diagnostic in a separate test checkout, so use clean inputs when staging a release.

## Visible Windows panel

The Windows desktop uses Wry 0.58.2 and the system WebView2 runtime. Each chat gets a separate temporary data directory and private environment. Tabs in the same chat can share cookies and local storage. Only the selected tab is visible. Hiding the pane, showing Settings or switching owners hides the native child. Deletion and disconnect retire its views. The panel has no agent message bridge. The managed browser still requires its own approval.

When WebView2 offers a download the app defers the decision, shows the source and filename, and waits for **Save…** or **Cancel**. It verifies the destination and writes into a private staging directory beside the chosen file. Final publication uses the checked file handle and refuses to replace an existing file. Focused Windows tests cover late collisions, file and folder substitutions, multi-link files, protected directories, alternate streams, size and path limits.

The local fixture ran twice in each layout, once with normal quit and once with forced termination. It checked first navigation, tab creation, history traversal, reload, tab closure, overlays, two chats on one origin, download decline, cancellation during transfer, exact completion and relaunch. On every run the server had sent 45,056 of 524,288 bytes at cancellation. Each run published only `complete.txt` with exactly 131,072 bytes. No download staging or partial files remained. No observed test processes survived.

The [live progress capture](progress.jpeg) shows the earlier relocated smoke run. The production build used the [real download review](review.jpeg), the Windows Save As dialog and the [saved result](saved.jpeg). The operator test checked the owning process, the suggested filename and the fresh absolute path in the dialog before saving. The first disposable home lacked its Desktop directory. After creating it, the save passed. The first lab wrapper then asserted on a normal interval between host exit and window teardown. Its cleanup log showed no surviving process. A fresh profile and a corrected wait independently verified both exits. See the [chooser receipts](chooser.json).

Two initial live log streams split a progress line between chunks. The complete native logs contained all 40 steps each. The Windows scenario now reads complete lines. [Four repeat runs](diagnostics.json) verified all 160 step records, with the same successful decline, cancellation, save and recovery outcomes.

**Exit boundary.** Normal exit left no WebView2 user-data directory. Abrupt termination bypasses desktop teardown and left one private `v1-web-*` directory in each disposable test run. Relaunch did not reopen it. The application does not scan the user's temporary folder to delete directories by prefix.

**Earlier runs.** The first in-memory egui harness omitted texture cleanup. Its corrected tests passed. The first end-to-end browser check stalled after a second script-only link click. The smoke build now dispatches a pointer press and release at the measured link position in its active loopback guest. It accepts only the fixture's four named links. An early successful run also revealed two WebView2 directories retained after normal shutdown. The application now retires the exact browser process handle before releasing the temporary directory, with a bounded shutdown wait.

## Reproduction

The temporary code references were [RustChrome](https://github.com/RustChrome/RustChrome/tree/3e41afae426fa08bba3f64792031ef1c7fd2a9de) and [Servo](https://github.com/servo/servo/tree/d3c09dcb1e33f1106af961a2bb2e9db953b1edf8). Neither project is a dependency. The Windows implementation uses Wry and WebView2 directly, and the app retains its existing Playwright driver.

Start with the [Windows build guide](../../WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi). Use a fresh profile and loopback-only fixtures. Keep the clean staging input separate from the developer browser. The worker contract is unchanged from the earlier Windows build. For the Rust checks, set `VARIANT1_TEST_PLAYWRIGHT_ROOT` to the checkout containing the pinned Playwright runtime and `VARIANT1_TEST_PLAYWRIGHT_APP` to the verified moved application directory.

```powershell
cargo test --locked --offline -p variant1-runtime --lib browser::
cargo test --locked --offline -p variant1-runtime --test browser_managed windows:: -- --ignored --test-threads=1
cargo clippy --locked --offline -p variant1-runtime --all-targets -- -D warnings
cargo test --locked --offline --manifest-path rust/desktop/Cargo.toml windows_browser
node --test scripts/setup-python.test.js scripts/test-native-rollout.test.js
node scripts/test-start-desktop.js
```

Use the [four desktop builds and two smoke layouts](../2026-12-21/README.md#graphical-tests). Assign the source smoke binary to `VARIANT1_NATIVE_BINARY` and the release host to `VARIANT1_RUST_HOST` with `VARIANT1_RUST_HOST_MODE=native`. The runner creates disposable app data. For each subsequent run choose a fresh captures directory.

```powershell
node scripts/test-rust-desktop.js --windows-browser --relaunch --captures "$work\panel-source"
node scripts/test-rust-desktop.js --windows-browser --relaunch --abrupt --captures "$work\panel-source-abrupt"
```

For the moved build clear the two host selectors, point `VARIANT1_NATIVE_BINARY` to the staged bundled smoke desktop and add `--bundled`. The opt-in `--windows-browser` check is separate from the existing `--managed-browser` approval check. Both are local. Do not reuse the production profile or the prior run's capture directory.
