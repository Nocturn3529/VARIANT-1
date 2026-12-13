# Rust host development

The standard app still launches Electron and the Python server. A development build can move the listener, storage, model loop and worker management to Rust in stages. The model continues to call `ipython(category, code)` in a persistent CPython interpreter for its chat. Python code runs with the local user's privileges. Use trusted test inputs and a separate profile and project for experiments.

## Choose the host

| Development launch | What runs |
| --- | --- |
| No host selector | The existing Python server |
| `VARIANT1_RUST_HOST` set to the absolute executable | The Rust host owns the desktop lifecycle and public API. One private Python service handles the existing application. The Rust host serves history, search and work inspector queries from the same stores. |
| The same executable with `VARIANT1_RUST_HOST_MODE=native` | The Rust host opens its own services directly. A CPython worker starts when a chat first executes code. There is no Python service adapter. |

The explicit mode `adapter` has the same effect as leaving the mode unset with the Rust executable selected. A startup error or an unavailable native operation does not retry the request through another host. Packaged Electron launches ignore the development executable selector.

The native mode requires a separate absolute `VARIANT1_DATA_DIR` when starting the executable directly. The [native desktop](NATIVE_DESKTOP.md) supplies one from its own profile configuration. The application root is the checkout with `backend/.venv`. The host opens the chat, work, kernel ledger, artifact and execution stores below the profile's `data` directory. It reads `config/llm_config.json` from that profile. The starting directory of an unbound chat is the profile directory unless an existing absolute `VARIANT1_PROJECT_ROOT` selects a project. Changing a chat's project retires its old interpreter before committing the new binding.

Leave the normal app profile untouched for development. The Rust host reads and writes existing SQLite formats. Opening a store can run recovery. Never open one profile with concurrent hosts. Quit the development app before switching modes. Unset the selectors and launch normally to return to the existing server. Switching hosts ends live Python state. The chat transcript and ledger survive in their profile. An uncertain cell outcome needs inspection before any manual retry.

## Exercise the host without an account

Set up the [development dependencies](SETUP.md) and [Rust tools](VALIDATION.md#rust-kernel-supervisor). From the repository root, run these checks in a shell with the Rust selectors unset. The Node runner and the interoperability tests create disposable profiles. The native tests use scripted providers on loopback.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --release --workspace
cargo test --locked --workspace
cargo test --locked -p variant1-host -- --ignored
cargo test --locked -p variant1-runtime -- --ignored --skip child_fixture --skip command_fixture --skip ws_fixture
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
  node scripts/test-python.js tests/test_rust_host.py tests/test_native_host_providers.py tests/test_inference_gateway_lifecycle.py -q
```

The ignored host checks need the local Python environment with SQLite FTS5 and Node. The last Cargo command runs cross-language tests. The skipped fixture functions are child-process entry points exercised by their parent tests.

For an end-to-end test with a real window on macOS, follow the [desktop harness instructions](NATIVE_DESKTOP.md#run-the-local-fixture). The `--capabilities --browser --relaunch` combination checks two chats, execution IDs, interpreter reuse, typed file continuation, an asynchronous command, transcript restoration and isolated WebKit stores. The desktop has its own Cargo workspace.

## Existing Python host with optional Rust services

The existing server and private adapter can also load individual Rust components. Their paths must be absolute and point to trusted builds for the current platform. Each selector is independent. The native host invokes its Rust runtime directly.

| Selector | Component |
| --- | --- |
| `VARIANT1_RUST_KERNEL_SUPERVISOR` | [Worker process and REPL transport](VALIDATION.md#rust-kernel-supervisor) |
| `VARIANT1_RUST_HOST_SERVICES` | [Signed bridge framing and file scanning](VALIDATION.md#rust-host-services) |
| `VARIANT1_RUST_EXECUTION_HOSTS` | Process and terminal transport from the `variant1-execution-hosts` library |
| `VARIANT1_RUST_MODEL_STREAM` | OpenAI-compatible streaming decoder from the `variant1-host` library |

After building the workspace, the following macOS checks exercise the Python service with those components and then add the Rust listener.

```sh
(
  export VARIANT1_RUST_KERNEL_SUPERVISOR="$PWD/target/release/variant1-kernel-supervisor"
  export VARIANT1_RUST_HOST_SERVICES="$PWD/target/release/libvariant1_host_services.dylib"
  export VARIANT1_RUST_EXECUTION_HOSTS="$PWD/target/release/libvariant1_execution_hosts.dylib"
  export VARIANT1_RUST_MODEL_STREAM="$PWD/target/release/libvariant1_host.dylib"
  node scripts/test-python.js tests/test_rust_host_models.py tests/test_rust_execution_hosts.py tests/test_rust_kernel_supervisor.py tests/test_rust_host_services.py -q
  npm run build:deck
  VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
    node scripts/test-desktop-host-native.js --chats 2 --read-file --command
)
```

## Current boundaries

The Rust listener binds IPv4 loopback, publishes its own PID and desktop owner in the port record, and authenticates the WebSocket and shutdown request. Adapter traffic uses a separate private key. The adapter listens on a Unix domain socket on macOS and Linux and loopback on Windows. The host observes adapter exit and desktop loss. Quit drains turns and stops owned processes.

Native mode currently supports qualified custom models on explicit loopback addresses using OpenAI Chat, Anthropic Messages or Gemini streaming. The fixture in [test_rust_host.py](../backend/tests/test_rust_host.py) shows the model entry and the corresponding trusted-local support matrix. The tests exercise model selection, cancellations, complete tool-call pairing, generation checks, typed file reads, commands, scoped process and terminal control, and recovery after an interrupted effect. Model selection alone does not send a prompt.

This is a development milestone. Provider account setup, the full capability catalog, the work scheduler, remote integrations, the complete desktop and release packaging still need parity checks. File patch approval is withheld without a host policy. The platform integration checks above have been run on Apple Silicon macOS. Linux and Windows still require runtime testing.
