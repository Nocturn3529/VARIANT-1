# Private builds and desktop checks

[Desktop guide](../NATIVE_DESKTOP.md) · [Stage and inspect an installation](../host/staging.md)

## Stage a private native build

For a release build from the checkout, follow the [Cargo staging instructions](../host/staging.md#stage-a-private-native-application-with-cargo). Use [the Rust host directly](../host/staging.md#stage-existing-native-executables) to package existing binaries. Use a desktop built with `bundled`. Keep the frozen worker, its `variant1-worker.json` and its adjacent `_internal` directory together. The host checks the worker, copies the public defaults and notices, and verifies the new package before publishing it. An occupied output path stops staging. Signing, installation and updates are separate steps.

The desktop driver is optional. From the checkout root, add `--desktop-driver-from "$PWD/bin/cua-driver"` to the host staging command to include the pinned driver. The host verifies the macOS signature and publisher before and after copying. Staging never launches or downloads the driver. Smoke mode keeps desktop control disabled.

For a private macOS smoke test, set `WORKER` to the absolute path of a matching frozen `variant1-worker`. Run these commands from the checkout root with Cargo's default target directories. Only the last command needs Node to drive the test window.

```sh
(
  set -euC
  cargo build --release --locked --offline -p variant1-host --bin variant1-host
  cargo build --release --locked --offline --manifest-path rust/desktop/Cargo.toml --features bundled,smoke
  trial="$(mktemp -d)"
  app="$trial/VARIANT-1 Native.app"
  host="$PWD/target/release/variant1-host"
  "$host" --stage-installation --desktop "$PWD/rust/desktop/target/release/variant1-desktop" \
    --worker "$WORKER" --out "$app" > "$trial/stage.json"
  "$host" --verify-installation "$app" --record "$trial/stage.json"
  VARIANT1_NATIVE_BINARY="$app/Contents/MacOS/variant1-desktop" \
    node scripts/tests/test-rust-desktop.js --bundled --desktop-status --capabilities --browser --relaunch
)
```

This check starts outside the installation with deliberately invalid development overrides. It compares the live host and worker executables against the staged files, checks that the worker is frozen and verifies that the host selectors and secret store key stay out of Python cells. Build with `--features bundled` alone to omit the test driver.

| Location | macOS | Linux and Windows |
| --- | --- | --- |
| Desktop | `Contents/MacOS/variant1-desktop` | `variant1-desktop` at the installation root |
| App root | `Contents/Resources` | Installation root |
| Host and worker | `bin/variant1-host` and `bin/variant1-worker` under the app root | Same paths with `.exe` on Windows |

The launcher sets `VARIANT1_RUST_PACKAGED=1` and `VARIANT1_RUST_HOST_MODE=native` for the host. Its profile must live outside the installation. An incomplete installation stops at launch. Keep the desktop, host and worker from the same build.

## Scope and checks

Development and local staging checks run on Apple Silicon. The current scope includes text chat with inline files, provider keys, custom endpoints, supported account sign-ins, chat organization, project folders, per-chat text editing and local Git review on macOS, Windows and Linux, interactive PTY screens, line input and process logs, message search, clarification forms, basic tool activity, model selection, context usage, per-chat Mutation settings, tool catalog controls, scheduled tasks, appearance, desktop driver status, explicit macOS permission requests, voice settings, spoken replies, browsing and reviewed tab images on macOS, dictation in the macOS bundle and separate chat windows. Check platform availability for detached panels, agent control of desktop apps, browser permissions and speech provider installation. Verify the exact [release build](../RELEASING.md) on each target system before publishing.

```sh
node --test scripts/tests/test-native-desktop-package.js
cargo fmt --manifest-path rust/desktop/Cargo.toml -- --check
cargo clippy --locked --manifest-path rust/desktop/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path rust/desktop/Cargo.toml --all-features
```
