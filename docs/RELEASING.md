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

1. Choose a clean commit. Bump the application version in `package.json` and
   both corresponding `package-lock.json` entries.
   Increase `nativeMsiVersion` in `package.json` for every new Windows build.
   The MSI's three numeric components determine upgrade order even for previews.
2. Follow [source setup](SETUP.md). Use Node 22, CPython 3.13.15 and Rust
   1.100.1 for the native target. Have the Windows SDK and MSVC on Windows,
   Xcode command line tools on macOS, or the Linux packages listed in the
   workflow. The browser and driver must both be available for a full build.
3. From the checkout, in Bash, run

   ```sh
   npm run setup:dev
   cargo fetch --locked
   cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
   python3.13 -IB scripts/tests/test-native-release.py
   npm run dist -- --revision "$(git rev-parse HEAD)"
   ```

   In PowerShell use `py -3.13` for `python3.13` and
   `npm.cmd run dist -- --revision (git rev-parse HEAD)`. Set
   `VARIANT1_PYTHON` to the exact interpreter path when multiple versions
   are installed. Use a fresh output directory via `--out` if
   `dist/native/<platform>` exists.

The packager freezes only the [worker](NATIVE_WORKER.md) in a new virtual
environment from its two build locks. It stages the verified executables
through [Cargo](host/staging.md#stage-a-private-native-application-with-cargo).
The Windows and Linux builders check SHA-256 pins for the WiX binaries or
appimagetool and its Type 2 runtime. To use local tools set
`VARIANT1_PACKAGE_TOOLS` to a folder with the exact filenames in
[native_packaging.py](../scripts/packaging/native_packaging.py). If a moving upstream
asset changes, restore a matching cached copy or review and test a new pin.

For local development, omitting `--revision` leaves the source revision unset.
The optional `--lean` flag skips Chromium and the driver. Use the same choices
for qualification. Release collection requires a revision and both components.

## Verify the exact download

Get the manifest hash from the originating build log or qualification job
summary. Check the source commit independently. Use a fresh directory for
one platform's files, with no extra files. From that same commit run

```sh
python3.13 -IB scripts/packaging/native-release.py qualify --input "$CANDIDATE" \
  --manifest-sha256 "$MANIFEST_SHA256" --revision "$(git rev-parse HEAD)"
```

The [verification script](../scripts/packaging/native-release.py) checks the manifest
before executing any downloaded program. It checks the installer and its
receipt, unpacks a private copy, verifies the installation with a separate
copy of the host, checks the frozen worker's readiness, then rechecks the tree.
Qualification compares the extracted `THIRD_PARTY_NOTICES.md` with the source
and checks the five embedded font notices. It also checks the CPython and
worker package entries in `bin/_internal/THIRD_PARTY_LICENSES.txt`. When
updating the desktop's default fonts, review the new crate's license texts
and update the [notice checks](../scripts/packaging/native_packaging.py) together.
The Mac check includes the driver signature. Windows uses WiX Dark to inspect
the MSI without registration. Linux also installs and removes the AppImage
using disposable prefix, desktop data and launcher directories.

Keep the original download intact. GitHub artifacts can lose executable
permissions. After checking the hashes, set `chmod +x` on a working copy of
the Mac or Linux verifier and on the AppImage for direct use. Use an absolute
verifier path. Check the [macOS update rehearsal](host/macos.md#rehearse-a-manual-macos-update),
[Windows qualification](WINDOWS_NATIVE_QUALIFICATION.md) and
[Linux qualification](LINUX_NATIVE_QUALIFICATION.md) on the target computers.
Record the package hashes, launch and quit, installation and return, interruption
recovery, shortcuts, file access, browser and permissions. Use disposable
accounts or profiles. Retain the originals and pre-return backups.

## Draft and publish

Only a push of a matching `v<version>` tag can create a draft. Release assembly
waits for all three platform checks, the Rust matrix and the worker and
tooling checks. It verifies each job's manifest digest again, requires one
worker contract, and attaches the native files and `SHA256SUMS` to the draft.
Preview versions are marked as prereleases. Existing releases are never replaced.

Before creating a draft the tag job checks the Windows upgrade order across
all published releases of this repository, including prereleases. It skips
drafts and legacy releases without a Windows MSI. For every native Windows
release the job verifies the published digest of `windows-package.json`,
the application tag, production MSI family and registration, and the MSI
name, size and digest. Missing or inconsistent evidence blocks the draft.
The first native Windows release establishes the baseline. Later releases
must have a `nativeMsiVersion` numerically higher than every published MSI.

Immediately before manual publication, rerun this read-only check from the
exact tag using the GitHub CLI authenticated for the release repository.
Replace `OWNER/REPOSITORY` with the destination of the draft.

```sh
python3.13 -IB scripts/packaging/native-release.py check-msi --repository OWNER/REPOSITORY
```

If another draft was published first and the number is now stale, stop.
Choose a higher MSI version and rebuild and qualify a new candidate.

Before publishing, compare the **tag build's** hashes with the tested files and
repeat on-device checks for different bytes. Review signatures, platform
warnings, installation instructions and rollback steps. The builds do not have
publisher signing or Apple notarization. The embedded Mac driver keeps its
vendor signature. CI does not publish, change the website, or emit Electron
update feeds. Native updates use the releases page and manual installation.
Keep private data, logs, accounts and model weights out of packages.

Keep the previous installer and a stopped profile backup for
[migration and rollback](NATIVE_MIGRATION.md). There is no legacy build target.

## Keep cua-driver current

The [driver workflow](../.github/workflows/cua-driver-bump.yml) checks
[upstream releases](https://github.com/trycua/cua/releases) at minute 17
of each hour on `main`. It picks the highest published `cua-driver-rs-vX.Y.Z`
among the latest 300 releases, including numeric tags marked as prereleases.
It skips drafts and suffixes such as `-rc.1`. Several upstream releases
between checks produce one proposal for the newest version.

The installer, Rust host and Python checks share
[`cua-driver.version`](../scripts/driver/cua-driver.version).
The [checksum file](../scripts/driver/cua-driver-sha256.json) covers two
architectures each on Windows and Linux and the universal macOS archive.
The read-only job requires all five published digests and verifies the
Linux x64 download and reported version. A fresh job recreates those pins
and checks that they match before writing to `automation/cua-driver-bump`.
An unchanged draft needs no push. Marking the PR ready for review pauses
automatic refresh while the PR is open.

Setup keeps one archive per target in `bin/.cua-driver-<platform>-<arch>.archive`.
Each run checks the archive against the pinned SHA-256 and compares the installed
driver with a fresh extraction. On macOS it also checks the bundle signature,
team and identifier. The first run after upgrading from a stamp-only install
may need a download. For offline setup, place the pinned archive under its
original release filename in `bin/cua-driver/`.

If setup stops during replacement, rerun it before using desktop control.
Setup can repair the payload from the verified archive and writes `VERSION`
last. The archive stays outside the packaged driver.

1. To check immediately, run **Actions → cua-driver bump → Run workflow**
   on `main`. Leave the version blank for discovery. For a rollback, enter a
   known-good exact version. Mark the rollback draft ready before the next
   scheduled check and pause the schedule if the newer version must stay out.
2. Enable GitHub Actions PR creation in the repository's workflow permissions.
   The workflow can open and refresh a draft. A maintainer with write access
   may need to [approve the CI run](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow)
   from the PR banner. Review the asset names and hashes against the upstream tag.
3. Check the three platform jobs, the signed Mac bundle, the MCP handshake
   and the disposable-window tests before merging manually. A merge changes
   future builds. For an existing checkout, run `node scripts/driver/install-cua-driver.js`
   after pulling and rebuild the host. Installed packages keep their bundled copy.
