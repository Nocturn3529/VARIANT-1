# Validation

Use the [full development setup](SETUP.md#use-the-full-development-environment)
and disposable local profiles. Agent code runs with your account's permissions.
Keep personal credentials, live providers and existing installations out of
routine test runs.

## Native desktop and host

From the repository root, after fetching both Cargo workspaces, run

```sh
npm start -- --check
npm run dev -- --check
npm test
```

Both launch checks validate the build and worker without opening a profile.
`npm test` checks the scripts, the Rust workspace and the default desktop
configuration. It builds the Rust host and selects that executable for the
integration suite. The Python test runner uses temporary fixture data and
checks for unexpected writes to the working tree's data and config.

### Worker and tooling

`npm run test:python` runs the CPython worker and packaging tests using
`worker/.venv`. Without `VARIANT1_RUST_HOST`, tests requiring the native
host are skipped. To run the integration tests separately, build the host
and pass an absolute executable path. Use the `.exe` suffix on Windows.

```sh
cargo build --frozen -p variant1-host
VARIANT1_RUST_HOST="$PWD/target/debug/variant1-host" node scripts/tests/test-python.js tests -q
npm run test:scripts
python3.13 -IBS scripts/driver/test_driver.py
python3.13 -IB scripts/tests/test-native-release.py
python3.13 -IB scripts/tests/test-native-windows-package.py
```

The Python runner starts in `worker/`. Pass paths relative to that directory,
for example `npm run test:python -- tests/tooling/test_validate_worker_lock.py -q`.
Python imports use the same topics, such as `tests.tooling.test_validate_worker_lock`.
Shared fixtures live directly in [worker/tests](../worker/tests).

The driver unit tests use mocks. The separate `scripts/ci/ci-*-desktop.py`
checks use the real pinned driver on the corresponding machine. Use a
dedicated test session for those checks. See [desktop fixtures](desktop/smoke.md#run-the-local-fixture)
for the graphical scenarios and [isolated browsing](host/testing.md#test-an-isolated-chromium-session)
for the managed browser suite.

### Interpret local results

Record the revision, OS and architecture, selected host and worker, command,
and passed, failed and skipped counts. Use `pytest -rs` to capture reasons.
A skip for a missing binary, browser or platform leaves that check open.
Run ignored cases individually with the prerequisites in their module.
The [project-search fixture](../worker/tests/chat/test_project_search.py)
uses a temporary profile and loopback provider. The [goal checks](../rust/runtime/tests/goals.rs)
cover restart pauses and usage retention. The [owner checks](../rust/host/src/identity.rs)
guard reuse of the profile after a dead host.

### Measure host latency

Use the command in [benchmark-host.py](../scripts/tests/benchmark-host.py)
with a locally built release host and its SHA-256. This opt-in run opens
fresh profiles, a loopback provider and up to ten resident Python kernels.
Readiness measures acceptance of chat input over an authenticated connection.
Record graphical startup separately on the target OS. Keep machine-specific
measurements local. Compare matching builds, hardware and settings.

To measure contention on the session owner's database lock and verify a
cancelled search that produces no rows, run

```sh
cargo test --frozen -p variant1-host --lib measure_context_prefix_and_writer_wait -- --ignored --nocapture
cargo test --frozen -p variant1-runtime --lib cancellation_interrupts_a_zero_hit -- --nocapture
```

## Rust kernel supervisor

The kernel supervisor is part of the root Rust workspace. If you keep rustup
under the ignored `runtimes/rust` directory, select it in your shell first.

```sh
export RUSTUP_HOME="$PWD/runtimes/rust/rustup" CARGO_HOME="$PWD/runtimes/rust/cargo"
export PATH="$CARGO_HOME/bin:$PATH"
```

### Run the Rust checks

CI checks the [two Rust workspaces](ARCHITECTURE.md#two-rust-workspaces) separately. The following Bash commands reproduce
the headless checks with a populated cache.

```sh
export RUST_TEST_THREADS=1
cargo fmt --all -- --check
cargo clippy --frozen --workspace --all-targets -- -D warnings
cargo test --frozen --workspace --no-fail-fast
cargo fmt --manifest-path rust/desktop/Cargo.toml --all -- --check
for features in "" bundled smoke bundled,smoke; do
  cargo clippy --frozen --manifest-path rust/desktop/Cargo.toml --features "$features" --all-targets -- -D warnings
  cargo test --frozen --manifest-path rust/desktop/Cargo.toml --features "$features"
done
```

## Installed builds

The [worker build](NATIVE_WORKER.md) uses its own frozen dependency set.
Verify a [relocated worker](NATIVE_WORKER.md#check-a-relocated-build), then
[rehearse a native rollback](host/testing.md#rehearse-a-native-rollback).
Archive tests use disposable directories. Keep real installer, desktop
permission and device checks separate.

The [workflow](../.github/workflows/ci.yml) runs worker tooling,
[native checks](../.github/workflows/native.yml) and
[package qualification](../.github/workflows/native-package.yml).
The macOS native checks include a lightweight ZIP. Full release builds
include the managed browser and desktop driver. See [release preparation](RELEASING.md)
for exact artifact verification and [platform checks](NATIVE_MIGRATION.md#platform-follow-up)
for on-device coverage. Record the revision, environment, commands,
results and skipped checks alongside any release claim. See the
[platform evidence index](evidence/README.md) for past records.
