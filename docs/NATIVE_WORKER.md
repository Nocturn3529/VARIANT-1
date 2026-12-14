# Package the CPython worker for the Rust host

The native host uses a separate Python 3.13 process for each active chat. The same executable can run an isolated tool candidate, an extension handler, the extension installer or the Edge speech client. The Rust host owns admission, process lifetime and the tool broker. Agent cells retain the Python interface described in [the host guide](NATIVE_HOST.md).

## Build in a private directory

Use the target platform and architecture. These shell commands start at the checkout root. The supported Python build for the current kernel profiles is 3.13.15. The worker has its own pinned dependency list. A local wheel mirror can supply the packages with pip's `--no-index --find-links` options.

```sh
stage="$(mktemp -d)"
python3.13 -m venv "$stage/env"
"$stage/env/bin/python" -I -m pip install -r backend/requirements-build.lock -r backend/requirements-worker-build.lock
"$stage/env/bin/python" -I -m pip check
(
    cd backend
    export PYINSTALLER_CONFIG_DIR="$stage/cache"
    "$stage/env/bin/python" -I -B -m PyInstaller --clean \
        --workpath "$stage/build" --distpath "$stage/root" variant1_worker.spec
)
export WORKER="$stage/root/bin/variant1-worker"
"$WORKER" --python-version
```

On Windows use the virtual environment's `Scripts\python.exe` and the packaged `variant1-worker.exe`. Keep the executable beside its entire `_internal` directory. Copy both together and preserve executable permissions and internal relative symlinks. The packaged host expects both under the app root's `bin` directory. The desktop staging procedure is in [Native desktop](NATIVE_DESKTOP.md#stage-a-private-native-build).

## Check a relocated build

Point `WORKER` at the copy to test. From the checkout root run

```sh
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
    cargo test --locked -p variant1-runtime --test packaged_worker -- --ignored --nocapture
```

The tests start real processes with temporary profiles. They check the parent gate, persistent Python state, data imports, a nested tool call, checkpoint restoration, offline wheel installation, duplicate extension requests and offline Edge discovery. The speech test imports the client without requesting audio. Running a worker role directly without its parent gate should fail. The version query runs without a gate.

On macOS the first data import can take tens of seconds to load native libraries and discover installed fonts. During packaging, [the freeze helper](../backend/worker_freeze.py) limits Matplotlib’s optional `system_profiler` font query to two seconds. If that query times out, Matplotlib continues with its normal font directories. Fonts registered only through the profiler may be unavailable on that first scan. The helper checks the exact pinned module digest and stops the build if the source has changed. Review the lookup and fallback before changing the pin. The source environment is untouched.

The Rust host can reuse a validated font index after orderly shutdown for up to 24 hours. It keys the copy by chat, workspace binding, worker command and system font policy. Each generation gets a fresh settings directory. A missing or invalid index triggers normal font discovery.

## Inspect worker resource use

For a live kernel, read `resources.limits` on the kernel status. The report records the generation, process ownership, requested settings and values actually applied by the host. A zero request disables that setting. An applied value of `null` means the host enforces no limit for that field.

Windows uses a Job Object for process count, per-process memory, aggregate memory and CPU limits. macOS and Linux use a process session for ownership and cleanup. They report nonzero Job settings as `unsupported`. The process memory pressure ratio compares the interpreter’s resident memory to the requested per-process amount. It can be present even on a system that cannot apply that limit.

An unavailable memory reading gives an unknown ratio. A measured zero stays zero. Rebuild older packaged workers to distinguish missing samples from zero. These settings leave the core and data profile identities unchanged.

## Scope

The package contains the core and data profiles, the Python tool authoring worker and the extension worker. Extension dependencies installed from compatible wheels have local test coverage. Builds that require an external compiler or a Python build backend need separate qualification. The packaged host runs Edge synthesis in a gated worker when the user requests it. That provider sends the supplied text to an external service. Discovery stays offline. Optional local speech engines use their own explicitly configured runtimes. The worker runs with the local user's privileges and the launch gate establishes process ownership. Only install trusted extensions.

Local staging leaves the existing application launch and release processes unchanged. Apple Silicon is the runtime test platform so far. Verify the native worker, extension dependencies, cancellation and process cleanup on Windows and Linux before a release.
