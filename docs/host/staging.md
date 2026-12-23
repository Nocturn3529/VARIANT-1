# Stage and inspect an installation

[Host guide](../NATIVE_HOST.md) · [Private builds and desktop checks](../desktop/staging.md)

## Stage a private native application with Cargo

On Windows x64, a verified stage and its external record are inputs to the
[native MSI builder](../WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi).
The installed managed browser uses a separate verified executable directory
per local session so Chromium can write diagnostics without changing the installation.

From the checkout, use a trusted [frozen CPython worker](../NATIVE_WORKER.md) for this platform and version. Keep `variant1-worker.json` and the entire `_internal` directory beside the worker executable. Choose a new absolute output path under an existing private directory. On macOS the name must end in `.app`.

```sh
cargo native --stage "/absolute/path/to/VARIANT-1.app" --worker "/absolute/path/to/bin/variant1-worker" > "/absolute/path/to/stage.json"
```

Cargo builds the release host and the bundled desktop offline using their lockfiles. The host checks the worker manifest, copies the executables, runtime and required resources into a temporary directory, and verifies the copy before publishing it. An occupied output path stops the operation. No application, profile or service starts during staging.

To include the managed browser, append `--managed-browser` to the command. The checkout must already contain the pinned Playwright wheel in `worker/.venv` and the matching browser files in `worker/.playwright-browsers`. The host checks the driver against the wheel’s `RECORD` and copies only the required platform directories for Chromium, the headless shell, ffmpeg and, on Windows, winldd. Missing or mismatched files stop the build. This option never downloads or launches the browser.

To include a trusted local desktop driver, append `--desktop-driver`. This option works independently of `--managed-browser`. It requires `bin/cua-driver/VERSION` to match the pinned version. On macOS the host checks the full `CuaDriver.app` signature, identifier and signing team before and after copying. On other platforms it checks the executable and records its digest. Staging and installation inspection never start the driver or request OS permissions.

Keep the `variant1.installation-stage.v1` JSON report with the build records. Compare all digests, including `managed_browser_sha256` and `desktop_driver_sha256` when selected, with trusted inputs and repeat the installation check after moving the application. Distribution signing, updates and OS permissions are separate steps.

### Stage existing native executables

Use a trusted Rust host, a desktop built with `--features bundled` and a frozen worker from the same build. Set `HOST`, `DESKTOP` and `WORKER` to their absolute executable paths. Choose a new absolute application path in `APP` and a new report path outside the app in `RECORD`. Run the host directly. The packaging flags are unavailable through `npm start` and `npm run dev`.

```sh
(
  set -euC
  "$HOST" --stage-installation --desktop "$DESKTOP" --worker "$WORKER" --out "$APP" > "$RECORD"
  "$HOST" --verify-installation "$APP" --record "$RECORD"
)
```

For the managed browser, include `--managed-browser-from "$PWD"` in the staging command from the checkout root. For the optional desktop driver, include `--desktop-driver-from "$PWD/bin/cua-driver"`. These options select existing files. Staging requires no Node command, Python server or running desktop.

Choose all components before staging. Adding a browser or driver later changes the installation tree and invalidates the recorded digest. To change the selection, stage a **new application** with a **new report**. Keep the earlier app and report together for rollback.

## Inspect a staged installation

Keep the original staging report outside the app in a trusted location. After moving the app, verify it before first launch from the same trusted source revision that built it.

```sh
cargo native --verify-installation "/absolute/path/to/moved/VARIANT-1.app" --record "/absolute/path/to/stage.json"
```

The checkout builds a local verifier. It reads the staged files without starting any program from the app or opening a user profile. On Linux and Windows, pass the installation directory containing `bin`. On macOS, pass the `.app` directory. A successful `variant1.installation-verification.v1` report has `status` set to `ok`.

The verifier compares the original component digests and `tree_sha256`, which covers relative names, entry types, file contents and link targets. Even adding a file changes the result. Permissions and extended attributes are outside the digest. On macOS and Linux, staging and verification separately require the desktop, host and worker executables to allow execution by the current user and to have neither the set-user-ID nor the set-group-ID bit. The desktop checks the host and worker again before starting the host. Keep the app closed during verification. Use a fresh staging report if the old one predates the tree digest. This comparison depends on a trustworthy original record and does not authenticate the publisher.

### Inspect components from a trusted app

Use the host inside the [staged native app](../desktop/staging.md#stage-a-private-native-build). Run this from outside the installation before opening a profile. On macOS the host is under `Contents/Resources/bin`. On Linux and Windows it is under `bin`.

```sh
"/absolute/path/to/bin/variant1-host" --check-installation
"/absolute/path/to/bin/variant1-host" --check-installation --desktop-sha256 "$EXPECTED_DESKTOP_SHA256"
```

Use the lowercase SHA-256 of the desktop executable from the trusted build record. The first command reports `review` with the observed desktop digest. The second reports `ok` only when the expected desktop digest matches and the remaining checks pass. A mismatch, a missing component or a damaged worker blocks the check with exit code 1. Invalid arguments return 2.

The `variant1.installation-check.v1` report includes the host, desktop, worker and runtime digests. Compare these against the build records. The host checks the bundled version, worker protocol, required roles, source contract, frozen payload and eight shipped resources. It never starts the UI, worker or server. Verify platform signatures separately and run a relocated launch test. Optional browser and desktop drivers have their own checks.

For a bundled Playwright runtime, compare `managed_browser_sha256` against your trusted staging report. The check also verifies the local digest file created by Cargo staging. Earlier script-built bundles can lack that file. Treat a missing digest in the report as a missing browser when the build was supposed to include one.
