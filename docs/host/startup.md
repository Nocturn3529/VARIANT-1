# Start the host and desktop

[Host guide](../NATIVE_HOST.md) · [First launch, profiles and quitting](../desktop/start.md)

## Launch the native development app

For a dedicated checkout, follow [Set up only the Rust app](../SETUP.md#set-up-only-the-rust-app) to prepare the worker and both Rust workspaces without npm. You can also use the [full development environment](../SETUP.md#use-the-full-development-environment). The two Rust workspaces have separate lockfiles. If the dependency cache is empty, populate it once from the repository root.

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
```

Run `cargo native --check` to verify the checkout offline. It checks the worker entry points, protocol and dependency versions with the worker's isolated CPython interpreter. It also imports the pinned data packages in a temporary directory and checks their loaded versions before building the Rust host and desktop. The check does not start a server, open the desktop, select an account or create the application profile.

If a package fails to load, run the [source data verifier](../NATIVE_WORKER.md#verify-a-source-environment) to see how far the imports get. Ordinary startup skips the full data import check. Optional browser components and platform permissions have separate checks.

Use `cargo native` to start the same pair, or `cargo native --release` for optimized builds. The launcher uses the executables reported by Cargo for the requested manifests. A build or worker check failure stops the launch. The desktop starts the native host, and the host starts a persistent CPython worker when a chat needs a cell.

For a disposable profile, supply `--profile-dir` with an absolute path outside the checkout. This overrides `VARIANT1_NATIVE_DATA_DIR` for the current launch. Otherwise the desktop uses its [dedicated profile](../desktop/manual.md#manual-use). For a copy of an existing profile, [pause background work during the trial](trials.md#open-a-copy-with-background-work-paused). Keep the regular app profile separate. To return to the regular native profile, quit the trial, unset `VARIANT1_NATIVE_DATA_DIR` and run `npm start`.

Both npm commands run the same offline Cargo launcher. Pass options after the npm argument separator.

```sh
npm start -- --check
npm start
npm run dev -- --release
```

Both npm scripts accept `--profile-dir` or `--trial-profile` with an absolute path. The leading `--native` spelling still works. There is no fallback when a build or worker check fails.

## Choose the host

`cargo native`, `npm start` and `npm run dev` select the matching Rust host.
A directly invoked source desktop requires an absolute executable path in
`VARIANT1_RUST_HOST`. A bundled desktop resolves the host inside its own
package. It never searches for a development executable.

Source service mode defaults to `native`. Use the launcher's
`--trial-profile` option for a separate trial. The host recognizes
`native-trial` for the corresponding source launch. The packaged launch
sets `VARIANT1_RUST_PACKAGED=1` and explicitly selects `native`.
The old `python` and `adapter` modes stop with an error. The CPython
worker has no application listener.

In a native source launch, the standard notebook, mutation, extension and
speech workers ignore the two interpreter overrides `PYTHONEXECUTABLE` and
`__PYVENV_LAUNCHER__`. The mutation worker starts in Python’s isolated mode.
A custom notebook executable keeps its own launch settings.

Build the native desktop and host from the same revision. On every connection
the desktop checks the server’s first message against the launch record.
The server must report that it is ready and return the same version and
instance ID. Native sessions must also match the requested trial mode and
window role. A detached window must name the selected chat. An older server
that omits the instance ID cannot complete this check. If the desktop cannot
connect after an update, quit the previous app and check both build versions
before reopening the profile.

Source startup checks for the Python cell and mutation entry points under `worker/kernel_runtime`. Keep the worker sources and `worker/.venv` available. Packaged builds verify the worker and its manifest in the installation.

The native mode requires a separate absolute `VARIANT1_DATA_DIR` when starting the executable directly. The [native desktop](../NATIVE_DESKTOP.md) supplies one from its own profile configuration. The application root is the checkout with `worker/.venv`. The host opens the chat, work, kernel ledger, artifact and execution stores below the profile's `data` directory. It reads `config/llm_config.json` from that profile. The starting directory of an unbound chat is the profile directory unless an existing absolute `VARIANT1_PROJECT_ROOT` selects a project. Changing a chat's project retires its old interpreter before committing the new binding.

Use a separate profile for development. Opening a store can run recovery. Quit the previous app before changing versions or modes.

Opening the same profile again in the same desktop mode asks the current window to come forward. A trial and a regular session are separate modes. Close the first window before switching modes. The desktop holds `desktop.window.lock` until its window exits, including while the backend reconnects. Empty `desktop.*.lock` files coordinate the request without passing command arguments or opening the backend connection record. Leave these files in place after a crash. The operating system releases the locks when the processes exit.

The Rust host acquires `data/.host-lifecycle.lock` and `data/.host-writer.lock` before setup, recovery or publication of a connection record. The lock files can remain after shutdown. Leave them in place. If startup reports an existing owner, quit the other app and its workers before retrying.

If the desktop and host both exit unexpectedly, reopen the native desktop with the Rust host. When a private `backend.json` remains, the desktop supplies its SHA-256 digest. The Rust host checks the file again under the profile locks, verifies that the old processes have exited or their IDs were reused, then publishes a fresh token. An unreadable, changed or ambiguous record blocks this recovery. Keep the profile and its connection file private. Earlier releases that launched a Python service directly did not perform this recovery.

After changing hosts, open **Context → Tools** in an affected chat. The first native turn may need **Update catalog**. Returning after changes made by the former Python service may require **Repair catalog**. Read the consequences before confirming. A rejected message stays out of the conversation and never reaches the provider. Send it again after the review. The [handoff tests](../../worker/tests/profiles/test_profile_handoff.py) check transcript and admission continuity in a disposable store, including a moved installation when the packaged worker is selected.
