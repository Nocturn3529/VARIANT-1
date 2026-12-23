# Desktop release rehearsals

[Host guide](../NATIVE_HOST.md) · [Desktop fixture options](../desktop/fixtures.md)

## Rehearse a release on a desktop

Run this check on each target platform using a graphical session, a local
[source environment](../SETUP.md#rust-desktop-and-host) and a matching
[frozen worker](../NATIVE_WORKER.md). Use trusted executables built from the
same checkout. Close other test windows and let the fixture control its own
windows until it exits. The fixture uses disposable profiles and a loopback
model. It never asks for a provider key.

Build both desktop variants with the test driver. Keep these builds private.
Use the ordinary builds without `smoke` for distribution.

```sh
cargo build --locked --offline --release -p variant1-host --bin variant1-host
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features smoke --target-dir target/source-test
cargo build --locked --offline --release --manifest-path rust/desktop/Cargo.toml --features smoke,bundled --target-dir target/bundle-test
```

The arguments below assume Cargo’s default host target directory. Set
`WORKER` to the absolute worker executable path. Choose a new output
directory outside the worker tree. The parent directory must exist.

```sh
node scripts/tests/test-native-rollout.js \
  --source "$PWD/target/source-test/release/variant1-desktop" \
  --bundled "$PWD/target/bundle-test/release/variant1-desktop" \
  --host "$PWD/target/release/variant1-host" --worker "$WORKER" \
  --out "$PWD/target/desktop-run"
```

In Windows PowerShell, set `$worker` to the full path of `variant1-worker.exe`
and run the same check from the checkout root.

```powershell
node scripts/tests/test-native-rollout.js `
  --source "$PWD\target\source-test\release\variant1-desktop.exe" `
  --bundled "$PWD\target\bundle-test\release\variant1-desktop.exe" `
  --host "$PWD\target\release\variant1-host.exe" --worker "$worker" `
  --out "$PWD\target\desktop-run"
```

The runner stages a temporary application, moves it and checks the installed
files against its staging record. Each build runs setup, trial mode, persistent
Python cells, history search, detached chats, turn controls and credential
review. Each scenario relaunches once after a normal quit and once after a
forced exit in separate profiles. Credential review uses a simulated store.

Add `--settings` to either command to run 64 cases in total. The runner uses
`rustc` to build a local model simulator for the startup preference review.
It previews plugin installation and activation with an inert fixture, cancels
both, reviews a model download and declines removal of a generated model.
It restores a saved notebook checkpoint, cancels a request to close Python
and verifies that the original worker is still running. A separate fixture saves
a context view, reads it back, searches the view and expands one entry without
starting a notebook. Other checks inspect search choices, messaging permissions and the speech and
service key panels. The fixtures use simulated services and disposable profiles.
The source build also opens the empty key forms and cancels them. The moved
app keeps credential access off. The runner verifies the named screenshots
and checks the number of local chat turns and worker launches for each case.

Add `--managed-browser` to stage the pinned Playwright and Chromium files from
this checkout and run four additional cases. The package check covers the
browser files before and after relocation. On macOS the fixture exercises
browser selection and tool calls. On Linux and Windows it checks the
headless-only settings, backs out of the approval screen and verifies that
approval is still required after relaunch. This check on Linux and Windows
does not start a browser session. With `--settings` and `--managed-browser` the runner checks 68 cases.

Add `--project-files` for four more cases. The fixture opens a disposable
project in the source and relocated apps and tests both quit and forced exit.
On all three platforms it checks a successful save and verifies that a
conflicting edit leaves the external change intact. Use all three flags for
72 cases. The [Windows project checks](../NATIVE_MIGRATION.md#check-windows-project-files)
also cover file identity and permissions.

Add `--compare-profiles` for two more cases. Each desktop opens the comparison
window once and checks a pair of stopped, disposable profiles. It must show one
retained turn, one extra turn and one extended branch. The fixture checks that
both profiles stayed unchanged and the regular app profile was never opened.
These two cases use a normal quit without a relaunch. All four flags together
run 74 cases.

To also check files and pending work, add `--verify-artifacts` alongside
`--compare-profiles`. Each desktop runs a second comparison and selects the
file check. The trial adds an empty file, so its file count increases while
the total bytes stay the same. Only the trial has an expired reservation for
a saved automation result. The check verifies both reports and captures the
file and work sections. All five flags together run 76 cases.

The output contains one record and a screenshot folder per successful run.
Only a complete run writes `checks.json`, after all requested cases, decoding and
hashing every screenshot, verifying the moved application again and removing
the temporary package. On a failure, keep the partial results and use a new
directory for a repeat. These checks leave platform signing, actual key
storage, live providers and device permissions for separate verification.

## Check saved desktop results

Keep the complete output directory, including `staged.json`, the individual
run records and the PNG folders. Record the SHA-256 of `checks.json` separately
on the machine that ran the test. To check a transferred copy, use a trusted
checkout of that revision with its Python environment. For example, to check
the extended Linux run, use

```sh
node scripts/tests/verify-native-rollout.js --target linux-x86_64 --settings \
  --sha256 "$EXPECTED_SHA256" "/absolute/path/to/desktop-run"
```

To check a rollback report alongside these results, add
`--handoff "/absolute/path/to/handoff.json" --handoff-sha256 "$HANDOFF_SHA256"`
with the digest recorded on the test machine. The two reports must agree on
the platform, application version, resources, host, worker and runtime. The
production desktop must differ from the test launchers. Add
`--production-sha256 "$DESKTOP_SHA256"` with the production launcher's digest
from your build record. Use `--production-startup` with the verifier to
require all four launches in the handoff file. Add `--second-launch` to require
a matching acknowledgement and a refusal of the other mode in every run. This also checks both handoff
results, including the number of calls, cell executions and retained receipts.

If the handoff includes `previous_native`, the verifier also checks both
earlier-host results. Use `--previous-host-sha256 "$PRIOR_SHA256"` with
`--handoff` to require them and match the earlier host to your build record.
Add `--previous-tree-sha256 "$PRIOR_TREE_SHA256"` to require both
`previous_packaged` results and verify the earlier installation digest.
Use `--first-launch` with the verifier to require the two additional
default-profile checks.

The other supported target names are `windows-x86_64` and `macos-aarch64`.
Omit `--settings` to accept the base set of 28 cases. Add `--managed-browser`
to require the four browser cases and a recorded browser payload digest.
If the handoff also includes the browser, the two payload digests must match.
Use `--production-browser` with `--handoff` to require this match. Add
`--production-startup` to require actual production desktop launches too.
Use `--project-files` to require all four project checks for the recorded
platform. Each result must include the edit and conflict screenshots and
report `filesReadOnly: false`. Use `--compare-profiles` to require the two offline
comparisons, including the form and result images from each desktop.
Require the extra file checks with `--compare-profiles --verify-artifacts`.
Without `--sha256` the command
reports the digest but cannot tell whether the report and its files were
replaced together. It checks the recorded build identities, desktop fixture,
application version and worker source digest. It then checks the run order,
receipts, activity counts, expected filenames and decoded PNGs. It does not
launch any executable from the report or contact a provider.

Use a separate run from each target system. Checking a copied report does
not exercise the desktop on the computer that verifies it.
