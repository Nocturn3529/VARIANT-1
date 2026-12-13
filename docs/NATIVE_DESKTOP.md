# Native desktop development

The native desktop is an opt-in Rust application. It uses egui, winit and wgpu for the interface. On macOS it embeds WebKit as a child view for web pages. The existing Electron app, `npm start` and packaged launches retain their defaults.

The desktop crate has its own workspace and lockfile under [rust/desktop](../rust/desktop). Run its checks explicitly. A build of the root workspace only builds the host and runtime components.

## Run the local fixture

Start from the checkout root with the [development setup](SETUP.md), including the project Python environment, Node, a graphical desktop and a recent stable Rust toolchain with Rust 2024 support. The [validation guide](VALIDATION.md#rust-kernel-supervisor) describes how to use the repo-local toolchain. These examples assume Cargo's default target directories and a macOS shell.

```sh
cargo build --locked --release -p variant1-host --bin variant1-host
cargo build --locked --manifest-path rust/desktop/Cargo.toml --features smoke
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --capabilities --browser --relaunch
```

The harness opens a real window. Give it control until the window closes. It supplies a temporary home, a fresh application profile, an HTTP model fixture on loopback and optional local web pages. It types into the model picker and composer, selects different models for two chats, checks their transcripts and inspects the host process tree. The smoke input driver is compiled only with the `smoke` feature and activated only for a marked test profile. The test harness uses Node and the project Python environment to exercise and inspect the app.

| Option | Coverage |
| --- | --- |
| `--tools` | Three scripted `ipython` calls in chat order A, B, A. Check unique execution IDs, persistent state, independent worker PIDs and ownership under the Rust host. Requires native host mode. |
| `--capabilities` | Includes the tool checks. Chat A reads a Unicode file in two ranges across turns. B awaits a command using `/usr/bin/printf`. The test compares hashes, worker generations and inventory IDs. |
| `--browser` | macOS only. Two tabs share one chat's test cookie. A third tab belongs to the other chat and has no cookie. The test switches chats and hides and reopens the panel. |
| `--abrupt` | Terminate the test UI abruptly and verify that its owned host, adapter if present, tested workers and port record disappear. |
| `--relaunch` | Start a second UI with the same disposable profile. Verify transcript and route restoration without new model turns. Combined with the relevant options, also verify the three tool rows, selected browser tabs and fresh website data. |
| `--captures DIRECTORY` | Write welcome, model picker and conversation images from the native renderer to a separate directory. |
| `VARIANT1_NATIVE_BINARY` | Use an absolute path to a smoke-enabled desktop binary when using a different Cargo target directory or release build. |

For comparison, exercise the Python host and the Rust host with its private Python adapter. Both commands run the same desktop. Start with both host selectors unset.

```sh
node scripts/test-rust-desktop.js --relaunch
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
node scripts/test-rust-desktop.js --relaunch
```

## Manual use

For a separate manual profile, leave the smoke feature off. Set `VARIANT1_NATIVE_DATA_DIR` to a dedicated absolute path. The macOS default is `~/Library/Application Support/VARIANT-1 Native`. The profile includes local conversation data and browser addresses. Keep each experimental host mode in its own profile. Use the local fixture above for a fully configured model without credentials.

```sh
VARIANT1_NATIVE_DATA_DIR="$PWD/.codex/native-manual" \
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
cargo run --locked --manifest-path rust/desktop/Cargo.toml
```

The Rust host in native mode runs its own API and store. Python cells still execute in per-chat CPython workers. Omitting `VARIANT1_RUST_HOST_MODE` selects the Rust host with its private Python service adapter. Omitting both host variables selects the existing Python server. Settings shows which combination was launched. The app locks its profile, verifies its own port record and checks loopback health before connecting. If the directory already contains a backend record it refuses to adopt it. Use a fresh directory for a separate instance.

- Use **Cmd+N** for a new chat, **Cmd+K** to search, **Cmd+B** to toggle the list and **Cmd+,** for settings.
- Select a model above the composer. Filter by model or provider, then use the arrow keys and Enter or click a row. A selected model shows the effort levels the host offers.
- Enter sends a message. Shift+Enter inserts a newline. The stop control targets the active chat's run. Conversation details shows the current model, token usage when available and a process refresh action.
- In the macOS browser, **+** opens another tab for this chat. Each chat has an in-memory WebKit data store for the lifetime of the app. Hiding the panel leaves pages alive. The profile remembers tab order, selection and eligible HTTP(S) addresses. URL fragments are removed and credentials and common authentication queries are excluded. Other paths and query strings can contain private information. Reopening the panel restores addresses without loading pages. Press **Go** to revisit one. Logins end on Quit.

## Scope and checks

This is a source build tested on Apple Silicon. The current scope is text chat, basic tool activity, model selection, conversation details, appearance and manual macOS browsing. Continue to use the existing desktop for provider setup, the complete workbench and detached layouts, automated browser control, sign-in popups, downloads, voice and release packaging. Other operating systems still need native integration testing.

```sh
cargo fmt --manifest-path rust/desktop/Cargo.toml -- --check
cargo clippy --locked --manifest-path rust/desktop/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path rust/desktop/Cargo.toml --all-features
```
