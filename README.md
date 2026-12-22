# VARIANT-1

**Work with local files, Python, and AI in one desktop workspace.**

VARIANT-1 brings a live Python environment, connected tools, and supported local
or cloud models into a desktop workspace for coding, research, and desktop work.
Keep variables, imports, and helper functions available across calls within a
live session, combine tools through Python, and inspect intermediate results.

The current preview is for technically comfortable users who want to inspect
and adapt multi-step workflows. Source launches and new [release builds](docs/RELEASING.md) use the
[Rust desktop and host](docs/SETUP.md#rust-desktop-and-host).
The published Electron packages and the optional Electron source launch
use a separate profile. Both apps keep a persistent CPython interpreter for
each live chat.

[Website](https://variant-1-silk.vercel.app/) · [Setup](docs/SETUP.md) ·
[Architecture](docs/ARCHITECTURE.md) · [Issues](https://github.com/Nocturn3529/VARIANT-1/issues)

## Status

VARIANT-1 is an early public **preview**, under active development.
Windows x64, Linux x86_64, and Apple Silicon macOS 14 or later packages are available in
[GitHub Releases](https://github.com/Nocturn3529/VARIANT-1/releases), with checksums
and release-specific installation instructions. Packaged launch checks do not
certify every provider, model, hardware combination, or desktop workflow.

**Native builds.** Choose the macOS arm64 ZIP, the Windows x64 MSI or
the Linux x86_64 AppImage. Check the file against the release checksums.
Updates are manual. Keep the previous installer and your profile backup
until you have checked the new build. See [migration and rollback](docs/NATIVE_MIGRATION.md).

**Linux AppImage.** In your file manager, allow the file to run as a program, then
open it. From a terminal, use `chmod +x ./VARIANT-1-*.AppImage` and
`./VARIANT-1-*.AppImage` in a directory containing just that one AppImage.
If FUSE is unavailable and local policy permits extraction, run
`APPIMAGE_EXTRACT_AND_RUN=1 ./VARIANT-1-*.AppImage`. This mode temporarily
extracts the application and needs space in your temporary directory.

The native Mac ZIP has no Apple notarization or publisher signature.
Check the release notes and your system's download policy before installation.
Current source can contain fixes newer than the latest published installer.
Use the release notes for the behavior and qualification of a downloaded build.

## What it provides

- **Continue work within a live session.** Reuse Python variables, imports, and
  helper functions across calls instead of recreating that working state for
  each step. Live state is not a guarantee of recovery after a restart.
  Click Cache in the footer to see the focused chat’s prompt reuse and Python kernel.
  Open Manage kernels for live cells, CPU, memory, and release controls. Closing a
  generation ends its live objects and background Python work.
- **Combine code and tools.** Work with files, processes, browser/desktop
  operations, and connectors through Python, with inspectable results. The ASTB
  tool-discovery layer exposes capabilities as needed through shared backend services.
  Search by method name to find its owning capability, category, and call signature.
- **Inspect execution and changes.** Activity distinguishes failures, stopped
  work, and uncertain outcomes. Bounded previews redact managed or recognized
  credentials and mark omitted content. Review Git changes in collapsible file
  cards with line numbers and bounded expansion of unchanged context. Browse
  a branch's complete delta against its detected or chosen base, browse history
  across branches without checkout, or inspect individually selected commits.
  Branch totals describe net changes. Selected-commit totals sum those commits'
  edits. Use the [Review pane](docs/NATIVE_DESKTOP.md) to compare without
  changing the checkout. Request commits, pushes, or pull requests
  through the agent.
- **Choose supported local or cloud inference.** Use local models, your own API
  keys or custom endpoints, or supported provider-account connections. Available
  features depend on the model, provider, and configuration.
- **Stay involved as work runs.** Steer or cancel execution, with explicit state
  and resource lifetimes. Stopping work does not undo actions already completed.
  Cancelling kernel startup retires that generation without retrying or running
  the cancelled request; a later explicit request can start normally.
- **Adapt tools when needed.** Optional chat-local tool authoring lets the model
  register its own helpers as tools or replace a failing tool method. What it
  registers stays until it or you roll it back. Authoring is off by default and
  does not train model weights.
- **Run a Goal in its owning session.** Set one objective with `/goal` in the
  composer. The agent takes another turn when the chat is idle and the Goal is
  active. It retains its conversation, model route, peer identity, and live
  Python state and can delegate to child agents or coordinate other chats.
  Pause, resume, edit, or clear the Goal from the chat. Stop pauses the Goal and
  interrupts the current turn. The agent checks the work against the objective
  before marking it complete. Managed processes and other resources have their
  own chat and tool lifetimes.
  Admitted Goal and peer work appears live in that same chat, with session,
  admission and run identities keeping separate executions isolated.
  Addressed peer requests wake idle sessions or reach an active turn at its next
  safe step. Request handles expose the recipient's settled answer and outcome.
  An optional Goal token budget asks the running turn to wrap up and prevents
  further continuation once reached. Goals are unlimited by default.
  Restart recovery surfaces consumed peer work without a settlement as uncertain,
  preserving its evidence for inspection.
  Delivered steering appears between the work before and after it. Opening an
  active chat restores its admitted task and delivered inputs before the final
  transcript is committed. Older evidence is accessible from the activity trace.

## Costs and model access

The app requires no VARIANT subscription. You supply the inference: local models
use your hardware, while cloud providers set their own costs, quotas, and account
requirements. OAuth authorizes access; it does not promise free inference.
OpenCode Zen and Go use API keys and an explicitly selected model. Their public
catalogs do not certify inference access; the retired anonymous Free connection
is no longer offered.

Model weights and native inference binaries are not stored in this repository.
For native chat, add a Claude Console or Google AI Studio API key under
**Settings → API keys**. Eligible subscribers can apply developer credits to API usage. [Account setup and billing](docs/SETUP.md#claude-and-google-accounts-in-native-chat)
Google subscription OAuth also requires an authorized client configuration that
this source preview does not bundle. See [Setup](docs/SETUP.md) for requirements
and limitations before choosing a connection.

## Run from source

On Apple Silicon macOS, Windows x64 or Linux x86_64, install Rust with
Cargo, CPython **3.13**, Node.js **22.12 or later** and Git. The
[Cargo-only setup](docs/SETUP.md#set-up-only-the-rust-app) also works
without Node.js.

```sh
git clone https://github.com/Nocturn3529/VARIANT-1.git
cd VARIANT-1
npm run setup:backend -- --native
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
npm start -- --check
npm start
```

`npm start` and `npm run dev` launch Rust with a dedicated profile. Existing
native profiles still open. The worker setup skips Electron and the Python
server. See the [setup guide](docs/SETUP.md#add-managed-browsing-to-the-rust-app)
for optional managed browsing and speech.

For computer use, run `node scripts/install-cua-driver.js` to install or
refresh the pinned driver.

### Electron setup

To open the previous desktop and its own profile, quit Rust, prepare the
[full environment](docs/SETUP.md#use-the-full-development-environment)
and run `npm start -- --electron` with Rust host selectors unset.

On its first Mac launch, Electron opens CuaDriver’s permission guide if desktop
access is missing. In System Settings → Privacy & Security, allow **CuaDriver**
under **Accessibility** and **Screen & System Audio Recording**. CuaDriver shows a
separate cursor during desktop actions. To finish setup later, open
**Settings → Desktop control → Allow CuaDriver** in VARIANT-1.

On a fresh profile, the model guide offers a local model or a cloud provider.
Choose **Set up later** to keep writing without sending your draft. Select
**Continue setup** in the composer to return to the guide. When you confirm a
cloud model, VARIANT-1 saves it for new chats and then applies it to the open
chat. Other chats keep their saved selections.

Provider Settings distinguishes saved accounts from recently checked connections.
Use **Check** to refresh a service’s status. Some providers allow model listings
even when you lack access to a particular model. Reconnect Nous Portal in Settings through
the installed Hermes account. The model picker shows the exact catalog IDs and
each model's advertised reasoning controls. Signing out in Provider Settings
also signs Hermes out.
The Mutation button in the bottom-right footer turns tool authoring on or off for the active chat. Select the build version to open Updates.
Start with sample files or recoverable copies while learning how a workflow behaves.

### Rust profiles

The [Rust-only setup](docs/SETUP.md#set-up-only-the-rust-app) uses CPython
for the worker and needs no Node.js, Electron or Python server. If you
already run Electron from source, keep your [full development environment](docs/SETUP.md#use-the-full-development-environment).

Run `cargo native --check` to load the pinned data packages and build the host
and desktop without opening a profile. Then run `cargo native` to open the app.
The earlier `npm start -- --native` spelling still works.

To try existing chats, quit both apps and make a verified copy of the
[installed Electron profile](docs/NATIVE_HOST.md#copy-data-from-an-installed-electron-app)
or [development profile](docs/NATIVE_HOST.md#copy-an-electron-development-profile).
Open the copy with `cargo native --trial-profile "/absolute/path/to/copy"`.
A trial pauses background jobs. Messages can still run tools or contact a model.

Quit the Rust app and [compare both stopped profiles](docs/NATIVE_DESKTOP.md#compare-an-original-profile-and-a-trial)
before returning to Electron. Reopen the installed app or run `npm start -- --electron`
in a full checkout. Changes saved in the trial stay in that copy.

## Execution and data

**This is not a sandbox.** Python and desktop tools run with your operating-system
permissions. They can change files and operate applications; choosing a project
folder does not restrict them to that folder. Inspect important results and keep
recoverable copies. Cancellation cannot reverse completed effects.

Cloud model requests send selected messages and tool results to the chosen
provider. Using a desktop app does not make cloud inference local.

Live Python state can be lost on restart, reset, eviction, or failure. Optional
portable checkpoints, durable chat records, and on-demand session context have
separate contracts, and not every live object is restorable. Agents retrieve
earlier session evidence through `session.context()`; the harness does not inject
stored profiles or inferred fact memories, or extract memories after turns.
Settings includes a Session context browser for frozen views, search, source
details, and JSONL or Markdown exports. Goal controls are in the chat composer.
Cross-session memory is deferred.
Portable checkpointing and
restoration are disabled by default. See [state lifetimes](docs/ARCHITECTURE.md#state-lifetimes).

Model routing Settings can configure ordered backup models and separate
routes for internal JSON, summary, and vision calls. Recovery is disabled by
default; saving routes does not change the selected main model.

Chat navigation offers recovery when an opening acknowledgement is lost.
Running indicators and retained tool rows reconcile with the native runtime;
an unobserved tool result remains explicit rather than being shown as success.
Archived project chats remain accessible in Archived.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md), [validation](docs/VALIDATION.md), and
[release management](docs/RELEASING.md). Report ordinary bugs through Issues with
redacted reproduction steps. For sensitive reports, use [SECURITY.md](SECURITY.md).

The experimental endurance controller in `experiments/live-canary/run_endurance.py`
creates a disposable lab with one Goal coordinator and independent cloud collaborators.
Initialize once, then run the same lab to retain its sessions and evidence:

```powershell
backend\.venv\Scripts\python.exe experiments\live-canary\run_endurance.py init --root "$env:USERPROFILE\Desktop\VARIANT-1-Endurance-Lab" --duration 7200
backend\.venv\Scripts\python.exe experiments\live-canary\run_endurance.py preflight --root "$env:USERPROFILE\Desktop\VARIANT-1-Endurance-Lab"
backend\.venv\Scripts\python.exe experiments\live-canary\run_endurance.py admit --root "$env:USERPROFILE\Desktop\VARIANT-1-Endurance-Lab"
backend\.venv\Scripts\python.exe experiments\live-canary\run_endurance.py run --root "$env:USERPROFILE\Desktop\VARIANT-1-Endurance-Lab"
```

Commit the tested source before initializing a pinned live phase. The controller
requires a disposable `OPENROUTER_API_KEY` for OpenRouter routes, or a platform-encrypted
credential file selected by `VARIANT1_ENDURANCE_CREDENTIAL_FILE`. The default lineup
uses Space Bunny and Qwen through OpenRouter and LongCat through Hermes's signed-in
Nous proxy. `--routes` accepts `openrouter::MODEL` and `hermes::MODEL`; existing bare
model IDs retain their OpenRouter meaning. OAuth tokens are not copied into the lab.
Catalog checks verify zero prompt/completion prices for both providers. LongCat
uses default reasoning without an invented effort scale. `status`, `pause`, `resume`,
`continue`, `stop`, and `export` use the same `--root`; `continue` is an explicit
operator action for blocked work. Reports distinguish artifact checks from full
mission qualification, which still needs review. Catalog checks and short runs
do not certify days of uptime or every browser/desktop stack.
`reconcile` optionally refreshes missing native usage and cost measurements from
OpenRouter generation metadata. It does not retrieve stored prompts or completions.

New unattended phases select managed headless Chromium in the isolated lab and
check that it can render before admitting agents. `admit --browser-check` adds a
local-page rendering and screenshot gate. Browser waits requiring user recovery
are recorded and stop the unattended phase; a working dashboard alone does not
prove that its coordinating agent remained active.

Original VARIANT-1 code is available under the [MIT License](LICENSE).
Third-party components retain their own licenses; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
