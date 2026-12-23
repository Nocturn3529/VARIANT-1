# Release process

`npm run dist` builds the Rust desktop and host, a frozen CPython execution
worker, managed Chromium and the pinned desktop driver. The distribution
contains no Electron runtime or Python web server. The [release workflow](../.github/workflows/ci.yml)
uses the [same native packager](../.github/workflows/native-package.yml) for
pull requests and version tags.

| Target | CI artifact | Installable file | Additional files |
| --- | --- | --- | --- |
| Apple Silicon macOS | `native-macos` | `.zip` containing `VARIANT-1 Native.app` | `macos-verifier` |
| Windows x64 | `native-windows` | Per-user `.msi` | `windows-verifier.exe` |
| Linux x86_64 | `native-linux` | `.AppImage` | `linux-verifier`, `install-linux-native.py` |

Each artifact also includes `native-<platform>.json` with the source revision
and file hashes, `<platform>-stage.json` describing the installed tree and
`<platform>-package.json` describing the installer. Keep these with the exact
matching verifier. Preserve the previous release separately for recovery.

## Build a candidate

1. Choose a clean commit. Bump the application version in `package.json`,
   both corresponding `package-lock.json` entries and `backend/server.py`.
   Increase `nativeMsiVersion` in `package.json` for every new Windows build.
   The MSI's three numeric components determine upgrade order even for previews.
2. Follow [source setup](SETUP.md). Use Node 22, CPython 3.13.15 and Rust
   1.100.1 for the native target. Have the Windows SDK and MSVC on Windows,
   Xcode command line tools on macOS, or the Linux packages listed in the
   workflow. The browser and driver must both be available for a full build.
3. From the checkout, in Bash, run

   ```sh
   npm run setup:backend
   cargo fetch --locked
   cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
   python3.13 -IB scripts/test-native-release.py
   npm run dist -- --revision "$(git rev-parse HEAD)"
   ```

   In PowerShell use `py -3.13` for `python3.13` and
   `npm.cmd run dist -- --revision (git rev-parse HEAD)`. Set
   `VARIANT1_PYTHON` to the exact interpreter path when multiple versions
   are installed. Use a fresh output directory via `--out` if
   `dist/native/<platform>` exists.

The packager freezes only the [worker](NATIVE_WORKER.md) in a new virtual
environment from its two build locks. It stages the verified executables
through [Cargo](NATIVE_HOST.md#stage-a-private-native-application-with-cargo).
The Windows and Linux builders check SHA-256 pins for the WiX binaries or
appimagetool and its Type 2 runtime. To use local tools set
`VARIANT1_PACKAGE_TOOLS` to a folder with the exact filenames in
[native_packaging.py](../scripts/native_packaging.py). If a moving upstream
asset changes, restore a matching cached copy or review and test a new pin.

For local development, omitting `--revision` leaves the source revision unset.
The optional `--lean` flag skips Chromium and the driver. Use the same choices
for qualification. Release collection requires a revision and both components.

## Verify the exact download

Get the manifest hash from the originating build log or qualification job
summary. Check the source commit independently. Use a fresh directory for
one platform's files, with no extra files. From that same commit run

```sh
python3.13 -IB scripts/native-release.py qualify --input "$CANDIDATE" \
  --manifest-sha256 "$MANIFEST_SHA256" --revision "$(git rev-parse HEAD)"
```

The [verification script](../scripts/native-release.py) checks the manifest
before executing any downloaded program. It checks the installer and its
receipt, unpacks a private copy, verifies the installation with a separate
copy of the host, checks the frozen worker's readiness, then rechecks the tree.
Qualification compares the extracted `THIRD_PARTY_NOTICES.md` with the source
and checks the five embedded font notices. It also checks the CPython and
worker package entries in `bin/_internal/THIRD_PARTY_LICENSES.txt`. When
updating the desktop's default fonts, review the new crate's license texts
and update the [notice checks](../scripts/native_packaging.py) together.
The Mac check includes the driver signature. Windows uses WiX Dark to inspect
the MSI without registration. Linux also installs and removes the AppImage
using disposable prefix, desktop data and launcher directories.

Keep the original download intact. GitHub artifacts can lose executable
permissions. After checking the hashes, set `chmod +x` on a working copy of
the Mac or Linux verifier and on the AppImage for direct use. Use an absolute
verifier path. Check the [macOS update rehearsal](NATIVE_HOST.md#rehearse-a-manual-macos-update),
[Windows qualification](WINDOWS_NATIVE_QUALIFICATION.md) and
[Linux qualification](LINUX_NATIVE_QUALIFICATION.md) on the target computers.
Record the package hashes, launch and quit, installation and return, interruption
recovery, shortcuts, file access, browser and permissions. Use disposable
accounts or profiles. Retain the originals and pre-return backups.

## Draft and publish

Only a push of a matching `v<version>` tag can create a draft. Release assembly
waits for all three platform checks, the Rust matrix, the backend suites and
frontend tests. It verifies each job's manifest digest again, requires one
worker contract, and attaches the native files and `SHA256SUMS` to the draft.
Preview versions are marked as prereleases. Existing releases are never replaced.

Before publishing, compare the **tag build's** hashes with the tested files and
repeat on-device checks for different bytes. Review signatures, platform
warnings, installation instructions and rollback steps. The builds do not have
publisher signing or Apple notarization. The embedded Mac driver keeps its
vendor signature. CI does not publish, change the website, or emit Electron
update feeds. Native updates use the releases page and manual installation.
Keep private data, logs, accounts and model weights out of packages.

The explicit development fallback remains `npm start -- --electron` with the
Rust host selectors unset. An independent legacy test build can use
`npm run dist:electron -- --publish never` after full Electron setup.
Existing Electron installations keep their own profiles. See
[migration and rollback](NATIVE_MIGRATION.md).

## Keep cua-driver current

The `cua-driver bump` workflow runs every Monday. When trycua/cua has a newer
`cua-driver-rs` release, it pins that version in `scripts/install-cua-driver.js`
from GitHub's published digests, checks that the Linux binary reports the version,
and opens or refreshes one draft pull request. Run it by hand from the Actions
tab to pin an exact version. It needs the repository setting that lets GitHub
Actions create pull requests, and pull requests it opens do not start CI on their
own: run CI on the branch, check desktop control on each platform, then merge.
