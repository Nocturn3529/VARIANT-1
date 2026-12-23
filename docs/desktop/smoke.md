# Desktop smoke tests

[Desktop guide](../NATIVE_DESKTOP.md) · [Desktop fixture options](fixtures.md)

## Run the local fixture

Start from the checkout root with the [development setup](../SETUP.md), including the project Python environment, Node, a graphical desktop and a recent stable Rust toolchain with Rust 2024 support. The [validation guide](../VALIDATION.md#rust-kernel-supervisor) describes how to use the repo-local toolchain. These examples assume Cargo's default target directories and a macOS shell.

```sh
cargo build --locked --release -p variant1-host --bin variant1-host
cargo build --locked --manifest-path rust/desktop/Cargo.toml --features smoke
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/tests/test-rust-desktop.js --capabilities --browser --relaunch
```

The harness opens a real window. Give it control until the window closes. It supplies a temporary home and a fresh application profile. Most scenarios also use an HTTP model fixture on loopback to check two independent chats, their transcripts and the host process tree. The setup scenario runs without a model provider. The smoke input driver is compiled only with the `smoke` feature and activated only for a marked test profile. The test harness uses Node and the project Python environment to exercise and inspect the app.

## Exercise individual scenarios

See the [option reference](fixtures.md) for the checks each scenario performs. Each line starting with `node` runs a separate scenario. Set both environment variables before running individual commands. Add `--abrupt` to force an exit before the relaunch.

```sh
(
  set -eu
  export VARIANT1_RUST_HOST="$PWD/target/release/variant1-host"
  export VARIANT1_RUST_HOST_MODE=native
  node scripts/tests/test-rust-desktop.js --questions --browser --relaunch
  node scripts/tests/test-rust-desktop.js --tab-image --relaunch
  # Requires the optional Playwright runtime
  node scripts/tests/test-rust-desktop.js --managed-image --relaunch

  node scripts/tests/test-rust-desktop.js --agent-browser --relaunch

  node scripts/tests/test-rust-desktop.js --browser-history --relaunch
  node scripts/tests/test-rust-desktop.js --browser-navigation --relaunch

  node scripts/tests/test-rust-desktop.js --manage --catalog --relaunch

  node scripts/tests/test-rust-desktop.js --desktop-status --automations --relaunch

  node scripts/tests/test-rust-desktop.js --browser-selection

  node scripts/tests/test-rust-desktop.js --voice-settings
  node scripts/tests/test-rust-desktop.js --dictation --relaunch
  node scripts/tests/test-rust-desktop.js --spoken-replies

  node scripts/tests/test-rust-desktop.js --runtime --relaunch

  node scripts/tests/test-rust-desktop.js --turns --relaunch

  node scripts/tests/test-rust-desktop.js --files --relaunch

  node scripts/tests/test-rust-desktop.js --compare-profiles

  node scripts/tests/test-rust-desktop.js --compare-profiles --verify-artifacts

  node scripts/tests/test-rust-desktop.js --continuity --relaunch
  node scripts/tests/test-rust-desktop.js --peers --relaunch
  node scripts/tests/test-rust-desktop.js --messaging --relaunch
  node scripts/tests/test-rust-desktop.js --existing-server --relaunch
  node scripts/tests/test-rust-desktop.js --checkpoint-restore --relaunch

  node scripts/tests/test-rust-desktop.js --patch-review --relaunch

  node scripts/tests/test-rust-desktop.js --desktop-review

  node scripts/tests/test-rust-desktop.js --tool-catalog
)
```

The fixture requires the Rust host. Run it with an absolute path to the
host from the same revision. It does not start a private Python server.
