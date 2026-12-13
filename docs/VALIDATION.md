# Validation

This page describes the available checks and their limits. It is not a claim
that a particular commit or installer has passed them. Record the exact commit,
environment, commands, and results when reporting validation.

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
cargo build --locked --release -p variant1-kernel-supervisor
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
`npm start` in a disposable development environment. Use an absolute path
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

## Native desktop tests

Desktop checks run separately:

```powershell
npm run test:deck:e2e
npm run test:python:desktop
```

Use a dedicated environment because these tests can create windows and processes.
The Deck suite includes native chat trace, peer, Review, provider routing, and
terminal resize checks.
On Windows, `test:python:desktop` adds the WinForms Desktop Fabric smoke after pytest. Run `node scripts/install-cua-driver.js` first and use an interactive desktop.
They are not prerequisites for every documentation-only pull request.

## Frozen backend and kernel checks

`npm run test:frozen` requires built backend and kernel outputs and the test
prerequisites used by the smoke scripts. The backend smoke test checks excluded
offline speech dependencies, the unconfigured-speech error, and WAV transport
through a local HTTP fixture. It does not require private Kokoro model weights.
The fixture verifies transport, not the quality of real speech synthesis.

See `scripts/test-frozen-backend-smoke.js` and
`scripts/test-frozen-kernel-smoke.js` for the exact prerequisites and assertions.
A successful source run does not replace these frozen-output checks.

## Packaged native-runtime checks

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

Complete the clean-system, CPU/no-NVIDIA, installation, update, and advertised
connection checks in [Release process](RELEASING.md) before publishing an installer.
