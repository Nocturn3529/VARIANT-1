# Package the CPython worker for the Rust host

The native host uses a separate Python 3.13 process for each active chat. The same executable can run an isolated tool candidate, an extension handler, the extension installer or the Edge speech client. The Rust host owns admission, process lifetime and the tool broker. Agent cells retain the Python interface described in [the host guide](host/work.md#worker-controls-and-background-work).

## Verify a source environment

For a source checkout dedicated to the native app, follow [Set up only the Rust app](SETUP.md#set-up-only-the-rust-app). The worker package build below uses its own environment.

Both `npm run setup:worker` and the full `npm run setup:dev` verify the data profile after installation. The check compares the pinned versions, imports each package in a temporary working directory and verifies the loaded versions. This catches incompatible native libraries during setup. A new copy of the environment can incur the same first-load cost on macOS.

For a freshly copied source checkout, run the same offline verification once after preparing the environment. On Windows use `worker\.venv\Scripts\python.exe` for the interpreter.

```sh
worker/.venv/bin/python -I -B scripts/ci/verify-worker-data.py
```

The host and test runner leave the normal worker startup and cell time limits unchanged.

## Build in a private directory

Use the target platform and architecture. These shell commands start at the checkout root. The supported Python build for the current kernel profiles is 3.13.15. The worker has its own pinned dependency list. A local wheel mirror can supply the packages with pip's `--no-index --find-links` options.

```sh
stage="$(mktemp -d)"
python3.13 -m venv "$stage/env"
"$stage/env/bin/python" -I -m pip install -r worker/requirements-build.lock -r worker/requirements-worker-build.lock
"$stage/env/bin/python" -I -m pip check
(
    cd worker
    export PYINSTALLER_CONFIG_DIR="$stage/cache"
    "$stage/env/bin/python" -I -B -m PyInstaller --clean \
        --workpath "$stage/build" --distpath "$stage/root" variant1_worker.spec
)
export WORKER="$stage/root/bin/variant1-worker"
"$WORKER" --python-version
```

On Windows use the virtual environment's `Scripts\python.exe` and the packaged `variant1-worker.exe`. Keep the executable, the entire `_internal` directory and `variant1-worker.json` together under the app root's `bin` directory. Preserve executable permissions and internal relative symlinks. Follow the [desktop staging procedure](desktop/staging.md#stage-a-private-native-build) to move the app.

## Pair the host and worker

Build both from the same checkout. The Rust build and the worker build compute the same SHA-256 from the ordered [worker inputs](../worker/worker_sources.txt), with CRLF normalized to LF. Include any new bundled Python modules or build inputs in that list. Rebuild both components after a change to those inputs or the application version.

The freeze collects CPython and dependency notices from the worker build environment using `requirements-worker-build.lock`. The manifest covers `bin/_internal/THIRD_PARTY_LICENSES.txt` along with the other runtime files.

The worker build launches one temporary, parent-authorized process. It checks the Python patch level, REPL protocol, both profiles, pinned dependencies and all five entry points without starting an extension, a speech request or an agent session. It writes the manifest after the checks succeed and the source and packaged contents still match their initial measurements.

Before binding its port, the installed host checks the worker manifest, executable digest and the names, sizes and contents of the runtime tree. It rejects missing or extra entries, changed files, absolute links and links that escape the tree. Replace a damaged installation with a complete matching build. Editing the manifest by hand can conceal damage.

This check detects incomplete and mixed builds. Publisher authentication still requires platform signing. If signing changes a nested executable or library, regenerate and verify the manifest after signing the nested files and before signing the outer app. The current development staging command produces a local test build.

## Check a relocated build

Point `WORKER` at the copy to test. Build the host with `cargo build --locked --release -p variant1-host` and adjust its suffix on Windows. From the checkout root run

```sh
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
    cargo test --locked -p variant1-runtime --test packaged_worker -- --ignored --nocapture
VARIANT1_RUST_TEST_WORKER="$WORKER" VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
    node scripts/tests/test-python.js tests/packaging/test_packaged.py \
    tests/packaging/test_onboarding.py::test_relocated_package_boots_without_checkout_or_writable_install -q
```

The tests start real processes with temporary profiles. They check the parent gate, persistent Python state, data imports, a nested tool call, checkpoint restoration, offline wheel installation, duplicate extension requests and offline Edge discovery. The speech test imports the client without requesting audio. Running a worker role directly without its parent gate should fail. The version query runs without a gate.

On macOS the first data import can take tens of seconds to load native libraries and discover installed fonts. During packaging, [the freeze helper](../worker/worker_freeze.py) limits Matplotlib’s optional `system_profiler` font query to two seconds. If that query times out, Matplotlib continues with its normal font directories. Fonts registered only through the profiler may be unavailable on that first scan. The helper checks the exact pinned module digest and stops the build if the source has changed. Review the lookup and fallback before changing the pin. The source environment is untouched.

The Rust host can reuse a validated font index after orderly shutdown for up to 24 hours. It keys the copy by chat, workspace binding, worker command and system font policy. Each generation gets a fresh settings directory. A missing or invalid index triggers normal font discovery.

## Inspect worker resource use

For a live kernel, read `resources.limits` on the kernel status. The report records the generation, process ownership, requested settings and values actually applied by the host. A zero request disables that setting. An applied value of `null` means the host enforces no limit for that field.

Windows uses a Job Object for process count, per-process memory, aggregate memory and CPU limits. macOS and Linux use a process session for ownership and cleanup. They report nonzero Job settings as `unsupported`. The process memory pressure ratio compares the interpreter’s resident memory to the requested per-process amount. It can be present even on a system that cannot apply that limit.

An unavailable memory reading gives an unknown ratio. A measured zero stays zero. Rebuild older packaged workers to distinguish missing samples from zero. These settings leave the core and data profile identities unchanged.

## Scope

The package contains the core and data profiles, the Python tool authoring worker and the extension worker. Extension dependencies installed from compatible wheels have local test coverage. Builds that require an external compiler or a Python build backend need separate qualification. The packaged host runs Edge synthesis in a gated worker when the user requests it. That provider sends the supplied text to an external service. Discovery stays offline. Optional local speech engines use their own explicitly configured runtimes. The worker runs with the local user's privileges and the launch gate establishes process ownership. Only install trusted extensions.

Local staging leaves the existing application launch and release processes unchanged. Runtime checks have run on Apple Silicon, [Windows x64](WINDOWS_NATIVE_QUALIFICATION.md) and [Linux x64](LINUX_NATIVE_QUALIFICATION.md). Verify the native worker, extension dependencies, cancellation and process cleanup on each release build.
