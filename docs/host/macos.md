# Private macOS builds and updates

[Host guide](../NATIVE_HOST.md) · [Host tests and rollback rehearsals](testing.md)

## Install and return to a private build on macOS

Installing a private Rust app leaves existing Electron installations unchanged. Keep the frozen CPython worker inside each native app.
Its notebook and extension roles remain part of the native build.

Install and update the Rust app manually. Keep each trusted `.app`, the
external staging report, the matching host used to verify it and their recorded
hashes together in separate build folders. The earlier app is the fallback.
The existing Electron DMG, ZIP and release-page update check belong to the
Electron desktop and its Python server. The native app uses its own profile and
has no release feed.

### Build and verify a native macOS ZIP

Choose a fresh directory under a private, existing folder. Use a resolved
absolute path, such as one under `/private/tmp` on macOS. With a matching
[frozen worker](../NATIVE_WORKER.md#build-in-a-private-directory), run this
from the checkout root.

```sh
OUT="$(pwd -P)/out"
mkdir -p "$OUT"
cargo native --archive-macos "$OUT/native-build" --worker "$WORKER"
```

Append `--managed-browser` or `--desktop-driver` to include the same
[optional components](staging.md#stage-a-private-native-application-with-cargo) as
`--stage`. The command builds the optimized host and bundled desktop, stages
the app, runs `ditto` and extracts the ZIP. A private copy of the standalone
host must match the staged host digest before it verifies either app.
The command checks the app and ZIP again before moving the result
to the requested directory. An existing file, link or directory blocks the
move. No profile opens.

The directory contains `VARIANT-1 Native.app`, `stage.json`, the ZIP and
`archive.json`. The filename includes the full preview version, architecture
and a prefix of the app tree digest. The archive report gives the ZIP name,
byte count and SHA-256 together with the stage, host and app hashes.
Keep that report with the trusted build records. Retain the matching
standalone host separately before rebuilding. In a standard checkout it is
`target/release/variant1-host`. This command does not sign, notarize or
publish a release. Signing changes files and requires fresh verification
of the final bytes.

### Use a verified build

Set `ZIP` and `RECORD` to the absolute paths of the ZIP and `stage.json`.
Use the independently saved ZIP digest and host for these checks.

1. Quit both apps. Compare `/usr/bin/shasum -a 256 "$ZIP"` with the saved hash
   before unpacking. Choose a new, empty `DEST` folder and run
   `/usr/bin/ditto -x -k "$ZIP" "$DEST"`. Move the **whole app** into a
   new private build folder. Keep the previous app intact. Cancel if Finder
   asks to replace or merge an existing app.
2. Check the final app with the matching trusted host from **outside** the app.
   Use the [installation check](staging.md#inspect-a-staged-installation) and compare
   `version`, `tree_sha256` and the component hashes with the saved record.
   Both macOS version fields omit the prerelease suffix. Different builds
   can have the same version. Stop on any mismatch or incomplete copy.
3. Make and [verify a trial copy](trials.md#check-a-copy-before-a-trial) of the stopped
   profile. For an [installed Electron profile](trials.md#copy-data-from-an-installed-electron-app),
   use the Electron-specific copy and comparison commands. To choose this exact
   build and copy, run `"$APP/Contents/MacOS/variant1-desktop" --trial-profile "$TRIAL"`
   with the new app's absolute path and the verified trial directory. Repeat the
   flag on each launch. An ordinary Finder launch can resume background work in
   the default native profile.
4. To return, quit both builds, keep backups of both profiles and
   [compare the stopped profiles](trials.md#compare-chat-history-after-a-trial).
   Verify the earlier app against its own record. To resume your original
   profile, open that app with its original settings. Any work done on the
   trial stays in the trial. Do not overwrite newer data with an older backup
   or repeat an action whose outcome is uncertain. If either app was only
   partly copied, keep both folders until a complete copy verifies.

## Rehearse a manual macOS update

On Apple Silicon, use the [full development environment](../SETUP.md#use-the-full-development-environment)
and two trusted, staged apps with distinct host and installation hashes. Keep
their reports and standalone host binaries outside the apps. Use canonical
absolute paths for all inputs and the output folder. On macOS, use
`/private/tmp` and `/private/var` in place of their shorter aliases.
Choose a new report path on a private volume. Allow room for one ZIP,
one full extraction, temporary copies and test profiles. Use the same APFS
volume for the earlier app and temporary directory so the earlier app can be
cloned.

```sh
worker/.venv/bin/python -IB scripts/tests/test-native-macos-install.py \
  --previous-app "$PRIOR_APP" --previous-record "$PRIOR_RECORD" \
  --previous-host "$PRIOR_HOST" --previous-host-sha256 "$PRIOR_HOST_SHA" \
  --previous-tree-sha256 "$PRIOR_TREE_SHA" \
  --candidate-app "$APP" --candidate-record "$RECORD" \
  --candidate-host "$HOST" --candidate-host-sha256 "$HOST_SHA" \
  --candidate-tree-sha256 "$TREE_SHA" \
  --candidate-zip "$ZIP" --candidate-zip-sha256 "$ZIP_SHA" \
  --with-handoff --out "$RESULT"
```

Use the ZIP and its lowercase SHA-256 from the trusted `archive.json` to
test that exact build. The script checks the original and an independent
copy. Omit both ZIP flags to let it build a temporary ZIP from the candidate.

The test checks a clean install, refuses damaged archives and mixed records,
simulates cancellation and verifies recovery between the two moves during
both replacement and rollback. It uses the same disposable installation path
throughout. With `--with-handoff` it also runs both packaged hosts
and their own CPython workers against a loopback model. It checks a saved chat,
receipts, attachments, duplicate submissions and one cell effect per build.
The test compares the stopped synthetic profiles while the app is absent
and after recovery. The original and a pre-return backup must stay unchanged.
The test deliberately exercises opening a newer **disposable** copy in the
older host. Check real data separately.

The foreground check for `computer.focus` changed its catalog description.
For that exact pair of releases, the rehearsal checks the old and new
catalogs, rejects stale or unconfirmed requests and explicitly approves the
change in each direction inside the disposable chat. The report records
both decisions in `data.catalog_reviews`. Other incompatible catalogs
stop the rehearsal. Real chats still require a user decision. Review
[Update catalog](../desktop/tools.md) before accepting, since a structural
update can discard custom tools and grants.

Keep the report and its printed SHA-256 for each run. Use a separate
output path for each pair.

- **Same-version replacement.** Use two builds with different host and
  installation hashes but the same full version. Expect `same_version`
  to be `true`. This tests replacing an app by hand and returning to the
  earlier build. It cannot show that a newer version was selected.
- **Private prerelease upgrade.** In an isolated copy, give the candidate a
  distinct, higher test prerelease version. Keep the root package and lockfile
  versions consistent. Build a new release host and [freeze its worker](../NATIVE_WORKER.md#build-in-a-private-directory)
  from the same inputs. Stage the whole app and keep its new record. Do not edit a
  finished package or worker manifest to simulate an upgrade. Use the last
  verified build as the previous app. Expect `same_version` to be `false`.
  Check `previous.version` and `candidate.version` against the two intended
  versions in order. A private test version is only for local rehearsal.

The test uses the supplied packages in order. It never ranks versions, checks
a feed, mounts a disk image or installs into the system Applications folder.
The test also leaves publisher identity, Gatekeeper and Finder launch untested.
Use the [desktop checks](rollout.md#rehearse-a-release-on-a-desktop) to exercise windows
and relaunches. Neither rehearsal changes the launch default.
