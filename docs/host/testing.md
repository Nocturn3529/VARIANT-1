# Host tests and rollback rehearsals

[Host guide](../NATIVE_HOST.md) · [Desktop smoke tests](../desktop/smoke.md)

## Exercise the host without an account

Set up the [development dependencies](../SETUP.md) and [Rust tools](../VALIDATION.md#rust-kernel-supervisor). From the checkout root, run the following commands with obsolete selectors unset. Use `variant1-host.exe` on Windows.

```sh
cargo fmt --all -- --check
cargo clippy --frozen --workspace --all-targets -- -D warnings
cargo test --frozen --workspace
cargo build --frozen --release -p variant1-host
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" node scripts/tests/test-python.js tests -q
```

The integration tests use loopback providers, private profiles and synthetic
records. Browser, driver and packaged-worker scenarios have separate inputs.
See [validation](../VALIDATION.md) for setup and coverage.

### Test an isolated Chromium session

With the pinned Playwright 1.61.0 wheel in `worker/.venv` and the matching Chromium builds and ffmpeg in `worker/.playwright-browsers`, run the following from the checkout. These tests create private profiles, use loopback pages and never open a personal browser.

```sh
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" VARIANT1_RUST_TEST_BROWSER=1 \
  node scripts/tests/test-python.js tests/browser/test_managed_browser.py tests/integrations/test_native_external_browser.py -q
VARIANT1_TEST_PLAYWRIGHT_ROOT="$PWD" cargo test --locked -p variant1-runtime \
  --test browser_cdp --test browser_legacy --test browser_shutdown --test browser_managed \
  -- --ignored --skip relocated_installed_runtime
node --test scripts/tests/test-stage-native-playwright.js
```

To test a relocated browser, [stage the app and browser together](staging.md#stage-existing-native-executables). Set `HOST`, `DESKTOP` and `WORKER` to the [verified executable paths](staging.md#stage-existing-native-executables). Set `APP`, `MOVED` and `RECORD` to fresh absolute paths in the same private directory. On macOS both application names must end in `.app`. This example uses the macOS layout. On Linux or Windows set `APP_ROOT` to the moved installation directory.

```sh
(
  set -euC
  APP_ROOT="$MOVED/Contents/Resources"
  test ! -e "$MOVED" && test ! -L "$MOVED" || exit 1
  "$HOST" --stage-installation --desktop "$DESKTOP" --worker "$WORKER" \
    --out "$APP" --managed-browser-from "$PWD" > "$RECORD"
  mv -n "$APP" "$MOVED"
  test ! -e "$APP"
  "$HOST" --verify-installation "$MOVED" --record "$RECORD"
  VARIANT1_TEST_PLAYWRIGHT_APP="$APP_ROOT" cargo test --locked --offline -p variant1-runtime \
    --test browser_managed relocated_installed_runtime -- --ignored
)
```

### Test a relocated installation

Build the [private CPython worker](../NATIVE_WORKER.md) first. Set `WORKER` to its absolute executable path next to the matching `_internal` directory.

The runtime interoperability tests switch between source and installed workers. The first filter excludes subprocess entry points exercised by parent tests and the packaged fixtures selected by the next two commands.

```sh
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime -- --ignored --skip fixture
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime --test packaged_worker -- --ignored
VARIANT1_RUST_TEST_WORKER="$WORKER" PIP_NO_INDEX=1 \
  cargo test --locked -p variant1-runtime --test context packaged_context_fixture -- --ignored
VARIANT1_RUST_TEST_WORKER="$WORKER" VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
  node scripts/tests/test-python.js tests/packaging/test_packaged.py -q
```

The bundled [release desktop](../RELEASING.md) sets `VARIANT1_RUST_PACKAGED=1` and `VARIANT1_RUST_HOST_MODE=native`. Its installation contains `package.json` with the matching app version, `config`, `bin/variant1-host`, `bin/variant1-worker` and `bin/_internal`. Windows executables have the `.exe` suffix. The installed host checks the location of its own executable, requires a live desktop owner and writes `backend.json` in a separate profile. It rejects a configured replacement worker. The kernel, mutation and plugin entry points all use the installed worker. These checks exercise a local staging layout. See [release qualification](../RELEASING.md) to verify the packaged artifact.

For an end-to-end test with a real window on macOS, follow the [desktop harness instructions](../desktop/smoke.md#run-the-local-fixture). The `--capabilities --browser --relaunch` combination checks two chats, execution IDs, interpreter reuse, typed file continuation, an asynchronous command, transcript restoration and isolated WebKit stores. Run `--agent-browser --relaunch` separately to exercise page handles from CPython. Use `--questions --browser --relaunch` to answer or skip an interactive question and check chat ownership. The desktop has its own Cargo workspace.

### Rehearse a native rollback

The offline handoff test creates an older-style profile in a temporary
directory using the Rust host. It copies the stopped profile, extends the
chat in trial mode and reopens the working copy in a regular session. It
checks duplicate rejections, receipts, charges, scoped artifacts and the
one-time cell effect. The original and the backup taken before the return
must stay unchanged.

By default the same Rust build plays both roles. This checks the protocol
and profile transitions. Provide a previous build below to check an actual
version change. See [the return procedure](trials.md#return-to-the-previous-app)
before reopening real data.

Run it from the checkout on each platform. With `WORKER` set as above, use

```sh
cargo build --locked --offline --release -p variant1-host --bin variant1-host
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features bundled --target-dir target/bundle
worker/.venv/bin/python -IB scripts/tests/test-native-handoff.py \
  --host "$PWD/target/release/variant1-host" --worker "$WORKER" \
  --bundled "$PWD/target/bundle/release/variant1-desktop" --out "$PWD/target/handoff.json"
```

In Windows PowerShell, run the same two Cargo commands. Set `$worker` to the
absolute worker executable path and run

```powershell
worker\.venv\Scripts\python.exe -IB scripts/tests/test-native-handoff.py `
  --host "$PWD\target\release\variant1-host.exe" --worker "$worker" `
  --bundled "$PWD\target\bundle\release\variant1-desktop.exe" --out "$PWD\target\handoff.json"
```

Choose a new filename for `--out`. Keep the printed SHA-256 separately from
the `variant1.native-handoff.v1` JSON file.
Check the component digests against your trusted builds. Each layout should
report three turns, six messages, four loopback requests, five rejected
duplicates and one cell execution. The relocated test verifies the staged
application before and after using its host and worker. It also starts the
production desktop with two conflicting disposable profile paths. The launcher
must reject them before opening a window or changing either directory.

To also rehearse an upgrade from an earlier Rust host, add
`--previous-host "$PRIOR_HOST" --previous-host-sha256 "$PRIOR_SHA256"`.
Use an absolute path to a trusted earlier host and its independently recorded
digest. The earlier executable must support source launches in this checkout
and use a compatible tool catalog. Each layout gets both its current-build
handoff and a separate disposable profile for the earlier Rust host. The old
host creates a chat, the candidate extends a copy, then the old host reopens
that copy and adds another turn. The candidate runs from source and from the
relocated package. In these two checks the earlier host runs from source.

For two additional handoffs, keep a trusted staged copy of the earlier
application and its original [staging record](staging.md#stage-a-private-native-application-with-cargo)
outside the app. Keep the earlier host executable used for verification
outside the app too. Add these flags to the earlier-host command.

```sh
--previous-app "$PRIOR_APP" --previous-record "$PRIOR_RECORD" \
  --previous-tree-sha256 "$PRIOR_TREE_SHA256"
```

Use absolute paths and the independently saved `tree_sha256` for this
exact earlier installation. The external host verifies the entire earlier
package before and after each handoff. The package’s own host creates
the chat and opens the copy after the candidate releases it. The candidate
and the returning app each run one cell using their own workers. The two
separate effects must each occur once. Expect five loopback requests for
each of these profiles. Keep the report outside both packages and test
installation and updates separately.

Add `--managed-browser` to stage the checkout’s local Playwright and Chromium
files in the production app. The handoff checks the installed files after
relocation and records their digest. It does not start a browser or install
dependencies. Run the [desktop checks](rollout.md#rehearse-a-release-on-a-desktop) to exercise browser controls.

On a machine with a graphical session, add `--production-startup` to the
handoff command to open the relocated production desktop. The test creates
a new temporary home and two empty profiles. It launches each profile
twice, checks the desktop's connection to the matching Rust host and verifies
that background scheduling runs only in the regular profile. The first
launch ends abruptly. The second must exit cleanly. On Windows the test
requests one ordinary close of the test desktop's main window. It fails if
it cannot identify that window or the desktop stays open. On macOS and
Linux the test sends SIGINT. Each time the host must stop and remove its
port record. Leave the test windows alone until they close.
The next test covers window interactions.

Add `--first-launch` with `--production-startup` for two more launches from
a disposable home. The fixture omits `VARIANT1_NATIVE_DATA_DIR` and starts
the executable from an unrelated directory. It checks that the first
regular launch creates the expected native profile and that the next one
retains the same chat. Both runs leave the simulated Electron profiles
unchanged. These checks cover the relocated executable. Test the platform
installer and normal OS launch shortcuts separately.

Add `--second-launch` with `--production-startup` to check a second
invocation while each desktop is connected. The same profile and mode
must acknowledge the focus request, retain the original host and keep
the existing connection. A switch between trial and regular mode must be
refused. The fixture checks the acknowledgement. Verify separately that
the operating system raises the existing window.
