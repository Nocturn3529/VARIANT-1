# Validation

This page describes the available checks and their limits. It is not a claim
that a particular commit or installer has passed them. Record the exact commit,
environment, commands, and results when reporting validation.

## Native desktop and host

The [CI workflow](../.github/workflows/ci.yml) calls the
[native checks](../.github/workflows/native.yml) separately from the
[Rust package builds](../.github/workflows/native-package.yml). Both run on macOS, Windows and Linux.
They check both source launch commands without opening a window, format and
lint the two Rust workspaces, run the workspace and four desktop test
configurations and select the optimized Rust host for the backend
integration tests. A separate step loads the Rust libraries for model
streaming and file services. An ordinary Python test run skips tests
that require a selected host or library.

The macOS job also freezes the worker using CPython 3.13.15 and the worker
locks. It checks a [native ZIP](NATIVE_HOST.md#build-and-verify-a-native-macos-zip)
and runs the packaged worker tests. That lightweight test app omits the managed
browser and desktop driver. The [release jobs](RELEASING.md) require both,
verify the exact downloaded installer and run the extracted worker. These headless checks leave graphical launches, platform permissions
and installed updates to [on-device qualification](NATIVE_MIGRATION.md).
CI does not publish the native app.

## Frontend and backend regression tests

After [source setup](SETUP.md), run:

```powershell
npm run test:frontend
npm run test:python
```

`npm test` runs both maintained suites. The Python runner isolates runtime and
configuration paths before importing backend services. Avoid importing
`server.py` merely to inspect it: importing it constructs durable services.

The public source includes synthetic fixtures and the live-canary Python modules
needed by regression tests. Historical run outputs and real-account benchmark
data are excluded. Live canaries use your own authorized accounts; the repository
does not supply a provider account. Choose cases, repetitions, and usage according
to the situation, the tests needed, and the user's specifications. A spend cap is
optional unless the user specifies one; honor any specified spend or usage limit.
Record observed usage, available cost information, and any uncertainty
in how the selected account or subscription reports consumption.

Repeat task qualification with `experiments/live-canary/qualify.py`, supplying
the provider route, model ID, reasoning effort, cases, and repetitions. The
default gate requires full task completion in three trials, with each case
finishing within its declared timeout. A routing-only desktop result does not
satisfy this gate. For example, use `--model grok --model-id grok-4.7
--reasoning-effort low --oauth-only` for the existing xAI subscription route.

`--max-cost-usd` is optional. When specified for a supported model, a source
backend meter reserves conservative request costs before dispatch. Observed
provider costs replace reservations; missing usage keeps its reservation.
API-equivalent estimates do not certify a subscription's billing or quota rules.
Evidence records exact source identity, route, seeds, outcomes, latency, and
available cost measurements under the locally ignored canary run directory.
Qualification checks the commit and working tree before and after each round.
Tracked edits, untracked runnable source, or a different commit fail the gate.

## Rust kernel supervisor

This source experiment is opt-in. Use a Rust toolchain with Cargo, rustfmt
and Clippy alongside the [normal development setup](SETUP.md). Run these
commands from the checkout root.

If you installed rustup under this checkout's ignored `runtimes/rust`
directory, select it in the current shell on macOS or Linux.

```sh
export RUSTUP_HOME="$PWD/runtimes/rust/rustup" CARGO_HOME="$PWD/runtimes/rust/cargo"
export PATH="$CARGO_HOME/bin:$PATH"
```

Build the local supervisor and run both sets of protocol checks.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release --workspace
node scripts/test-python.js tests/test_kernel_protocol_fixtures.py tests/test_kernel_launch_selection.py -q
```

For a Python-only baseline, leave `VARIANT1_RUST_KERNEL_SUPERVISOR` unset
and run `node scripts/test-python.js tests/benchmark_kernel.py -q -s`.
Use the release executable from the same checkout for the delivery tests
and comparison. On macOS and Linux, limit the setting to the two commands.

```sh
VARIANT1_RUST_KERNEL_SUPERVISOR="$PWD/target/release/variant1-kernel-supervisor" \
  node scripts/test-python.js tests/test_rust_kernel_supervisor.py tests/test_kernel_write_lifecycle.py -q
VARIANT1_RUST_KERNEL_SUPERVISOR="$PWD/target/release/variant1-kernel-supervisor" \
  node scripts/test-python.js tests/benchmark_kernel.py -q -s
```

On Windows, run in a fresh PowerShell session.

```powershell
$env:VARIANT1_RUST_KERNEL_SUPERVISOR = (Resolve-Path -LiteralPath .\target\release\variant1-kernel-supervisor.exe).Path
try {
    node scripts/test-python.js tests/test_rust_kernel_supervisor.py tests/test_kernel_write_lifecycle.py -q
    if ($LASTEXITCODE -ne 0) { throw "Supervisor checks failed" }
    node scripts/test-python.js tests/benchmark_kernel.py -q -s
} finally {
    Remove-Item Env:VARIANT1_RUST_KERNEL_SUPERVISOR
}
```

The runner alternates the order of the two modes over four rounds at one,
four and eight concurrent chats. Each trial uses fresh stores and temporary
projects. Scripted `ipython` calls exercise the real worker, a retained
variable, top-level await and a synthetic `read_file` handler through the
broker. No model account or network service is needed. Set
`VARIANT1_BENCHMARK_ROUNDS` to a positive integer for longer runs.

`KERNEL_SAMPLE` lines contain the measurements and `KERNEL_SUMMARY` lines
give sample counts, medians and nearest-rank p95. Ready time starts at the
first cell request and includes any wait for a launch slot. Nested latency
includes the entire cell. CPU time combines user and system time for the
host during the workload and for each new worker and supervisor since launch.
RSS is sampled after the workload and can include shared pages. Save the log
with the commit, build profile and platform. These timings exclude Electron,
inference and installer startup.

To test the application, fully quit it and set the same variable for
`npm start -- --electron` in a disposable development environment. Use an absolute path
to a trusted executable. The host resolves the path when constructing the
kernel manager. An empty or invalid setting fails startup. A failed
supervised launch stays on the selected path. To return to direct Python
launches, quit the app, unset the variable and start a fresh host. Quitting
ends live Python state.

On Windows the supervisor uses one additional process slot in the existing
Job Object. The host rejects an explicit `max_processes=1` with this option.
Allow room for the interpreter, any virtual environment launcher and the
child processes your cells need. The default of zero leaves the count
unlimited. Opting in never raises a configured limit.

For the Electron check, run `npm run build:deck` and then
`node scripts/test-desktop-host-native.js --chats 2` once per launch mode.
This uses a disposable profile and a local scripted provider. Use `--chats`
with a count from 1 to 8 to check retained chats, or add `--abrupt` to
exercise loss of the test desktop. Run native checks in a dedicated desktop
session.

## Rust host services

Use the same toolchain and `cargo build --locked --release --workspace` as
above. On Apple Silicon, the SHA-256 implementation uses the platform
assembler supplied with the Xcode Command Line Tools. This experiment
selects the bridge codec and `read_file` scanner together. The worker
supervisor is a separate option. With both settings unset the host and
worker use the default Python paths.

Set `VARIANT1_RUST_HOST_SERVICES` to the absolute path of the trusted
shared library. At startup the backend checks ABI version 1 and all
required exports before constructing the application services. An empty
path, a relative path, a missing library or a mismatched build stops startup.
The selected library runs inside the backend and stays fixed for that
process. The persistent CPython worker receives neither Rust selector. Quit the app
and unset the variable before restarting to return to the Python services.

The Rust codec rejects JSON objects whose first key is
`$serde_json::private::Number`. The JSON parser reserves that name for
arbitrary-precision numbers. Rejecting an ambiguous object preserves the
distinction between numbers and user data.

Compare each host in a fresh process. On macOS or Linux, run these commands
from the checkout root in a subshell.

```sh
(
  set -e
  unset VARIANT1_RUST_KERNEL_SUPERVISOR VARIANT1_RUST_HOST_SERVICES
  node scripts/test-python.js tests/test_builtin_file_spine.py tests/test_rust_host_services.py -q
  node scripts/test-python.js tests/benchmark_read_file.py -q -s
  case "$(uname -s)" in
    Darwin) export VARIANT1_RUST_HOST_SERVICES="$PWD/target/release/libvariant1_host_services.dylib" ;;
    Linux)  export VARIANT1_RUST_HOST_SERVICES="$PWD/target/release/libvariant1_host_services.so" ;;
    *) exit 1 ;;
  esac
  node scripts/test-python.js tests/test_rust_host_services.py tests/test_rust_kernel_bridge.py tests/test_native_bridge_codec.py tests/test_builtin_file_spine.py -q
  node scripts/test-python.js tests/benchmark_read_file.py -q -s
  export VARIANT1_RUST_KERNEL_SUPERVISOR="$PWD/target/release/variant1-kernel-supervisor"
  node scripts/test-python.js tests/test_rust_kernel_supervisor.py tests/test_rust_host_services.py tests/test_rust_kernel_bridge.py tests/test_native_bridge_codec.py -q
)
```

On Windows, use a fresh PowerShell session. Run the same Node commands
with the variables unset first, then select the host library with
`$env:VARIANT1_RUST_HOST_SERVICES = (Resolve-Path -LiteralPath .\target\release\variant1_host_services.dll).Path`.
Add the supervisor setting from the previous section for the combined
check. Remove both variables or close that shell afterward.

`benchmark_read_file.py` uses a disposable project, a persistent interpreter
and real broker calls. It measures a small file, a multipart inline result,
a scoped artifact and a late window in a file above the complete-read cap.
After warmup each `READ_SAMPLE` includes the caller's cell duration and
the time spent in its file handler, both in milliseconds. Set
`VARIANT1_BENCHMARK_ROUNDS` to change the six measured rounds per case.
Compare like-for-like builds with the same supervisor setting. These
timings exclude model inference and the desktop.

After `npm run build:deck`, run
`node scripts/test-desktop-host-native.js --chats 2 --read-file` with each
selector alone, both together and both unset. Add `--abrupt` to check
cleanup after desktop loss. The scenario checks independent chats,
Unicode file windows and hashes across reload, a multipart response and
the library mapped by the backend when selected.

## Rust host and desktop

See [Rust host development](NATIVE_HOST.md) for the listener, native session
and worker checks, and the optional model and execution libraries. See
[Native desktop development](NATIVE_DESKTOP.md) for the separate GUI workspace
and the two-chat test with a local model fixture.

For a release candidate, follow the [migration checks](NATIVE_MIGRATION.md#checks-before-switching-distributed-packages)
on each target desktop. Keep the rollback results and GUI checks with the
matching executable hashes.

## Electron fallback and Python desktop tests

Use the full development environment for these additional checks.

```powershell
npm run test:deck:e2e
npm run test:python:desktop
```

Use a dedicated environment because these tests can create windows and processes.
The Deck suite includes native chat trace, peer, Review, provider routing, and
terminal resize checks.
On Windows, `test:python:desktop` adds the WinForms Desktop Fabric smoke after pytest. Run `node scripts/install-cua-driver.js` first and use an interactive desktop.
They are not prerequisites for every documentation-only pull request.

## Frozen backend and kernel for Electron

`npm run test:frozen` requires built backend and kernel outputs and the test
prerequisites used by the smoke scripts. The backend smoke test checks excluded
offline speech dependencies, the unconfigured-speech error, and WAV transport
through a local HTTP fixture. It does not require private Kokoro model weights.
The fixture verifies transport, not the quality of real speech synthesis.

See `scripts/test-frozen-backend-smoke.js` and
`scripts/test-frozen-kernel-smoke.js` for the exact prerequisites and assertions.
A successful source run does not replace these frozen-output checks.

## Legacy Electron package checks

`npm run test:native:packaged` checks the unpacked application's native payload.
It verifies the pinned desktop driver and checks that llama.cpp is absent. On
macOS it verifies the app and its nested code, both frozen Python executables,
and CuaDriver's vendor signature. It can run on a machine without CUDA.

On a clean Windows machine, run `./scripts/test-nsis-lifecycle.ps1` for an
install, Main Deck launch, same-version reinstall, second launch, and uninstall.
It defaults to the current x64 Setup in `dist`. Pass `-InstallerPath` to select
a different Setup for the same product. The test requires an unused installer
registration and a fresh temporary installation directory. It verifies that
the registered uninstaller removes both the payload and the registration.

For a Rust package, use the [release verification steps](RELEASING.md#verify-the-exact-download)
and the [on-device checklist](NATIVE_MIGRATION.md#checks-before-switching-distributed-packages).
