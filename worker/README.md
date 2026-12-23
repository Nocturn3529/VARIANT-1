# CPython worker

The [Rust host](../rust/host/) owns the application session, routes tool calls
and checks approvals. The [kernel supervisor](../rust/kernel-supervisor/)
starts CPython for a chat and manages its lifetime. The worker receives its
role and communication channels from the parent process.

## Start here

Run commands from the repository root. Follow [source setup](../docs/SETUP.md)
for prerequisites and the two Cargo fetches.

- `npm run setup:worker` creates or updates `worker/.venv` for source launches.
- `npm run setup:dev` also provisions the test dependencies, managed browser
  and desktop driver.
- `npm start -- --check` builds the desktop and host and checks that the
  worker can load its required modules without opening a window.

Virtual environments contain absolute paths. After moving a checkout, create
a fresh environment with the appropriate setup command if the old one still
points to the previous location.

## Follow a worker change

| Task | Entry point |
| --- | --- |
| Inspect role selection or offline readiness | [native_worker.py](kernel_runtime/native_worker.py) |
| Follow the parent gate and kernel startup | [worker_main.py](kernel_runtime/worker_main.py) |
| Check the REPL wire format | [repl_protocol.py](kernel_runtime/repl_protocol.py) and [protocol fixture](tests/fixtures/kernel_protocol.json) |
| Change the packaged worker | [Freeze spec](variant1_worker.spec), [bundle checks](worker_bundle.py) and [notices](worker_notices.py) |

The [worker source list](worker_sources.txt) defines the inputs hashed by
both the [host build](../rust/host/build.rs) and the worker bundle. Add new
runtime inputs to this list and rebuild both products together. Keep local
data, build output and test fixtures outside it.

## Find tests

The Python suite also exercises the Rust app over loopback. Paths passed to
`npm run test:python` are relative to this directory. For example, after
the full development setup, run a focused package check with

```sh
npm run test:python -- tests/packaging/test_native_worker_bundle.py -q
```

Use `npm test` to build the host and run its integration cases. A standalone
Python run skips cases that require an unavailable host or packaged worker.

| Area | Suites |
| --- | --- |
| App behavior | [Host](tests/host/), [chat](tests/chat/), [profiles and recovery](tests/profiles/) |
| Execution | [Kernel](tests/kernel/), [models](tests/models/), [tools](tests/tools/) |
| Connected features | [Browser](tests/browser/), [integrations](tests/integrations/) |
| Build and distribution | [Tooling](tests/tooling/), [packaging](tests/packaging/) |

Shared setup lives in [conftest.py](tests/conftest.py). Keep reusable fixture
helpers at the [test root](tests/) and static samples in [fixtures](tests/fixtures/).
