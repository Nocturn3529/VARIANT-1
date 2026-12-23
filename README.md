# VARIANT-1

**Work with local files, Python, and AI in one desktop workspace.**

VARIANT-1 brings a live Python environment, connected tools, and supported local
or cloud models into a desktop workspace for coding, research, and desktop work.
Keep variables, imports, and helper functions available across calls within a
live session, combine tools through Python, and inspect intermediate results.

The Rust desktop and host run chat, storage, scheduling, model requests and
tool approval. A supervised CPython worker keeps the live state for each
active chat. Source launches and [release builds](docs/RELEASING.md) use
the same architecture.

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
  tool-discovery layer exposes capabilities as needed through the Rust host.
  Search by method name to find its owning capability, category, and call signature.
- **Inspect execution and changes.** Activity distinguishes failures, stopped
  work, and uncertain outcomes. Bounded previews redact managed or recognized
  credentials and mark omitted content. Review Git changes in collapsible file
  cards with line numbers and bounded expansion of unchanged context. Browse
  a branch's complete delta against its detected or chosen base, browse history
  across branches without checkout, or inspect individually selected commits.
  Branch totals describe net changes. Selected-commit totals sum those commits'
  edits. Use the [Review pane](docs/desktop/workspace.md#review-local-git-changes) to compare without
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
npm run setup:worker
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
npm start -- --check
npm start
```

`npm start` and `npm run dev` launch Rust with a dedicated profile. Existing
native profiles still open. The [full development setup](docs/SETUP.md#use-the-full-development-environment)
adds test dependencies, managed Chromium and the desktop control driver.
Use `cargo native` directly for a [setup without npm](docs/SETUP.md#set-up-only-the-rust-app).

### Rust profiles

The Electron launcher and Python web service have been retired. Their
profiles stay separate. To inspect old data, quit the app that owns it
and follow the [offline profile guide](docs/host/profiles.md#inspect-a-stopped-profile).
Use `cargo native --trial-profile "/absolute/path/to/copy"` to open a
verified copy with background jobs paused. Changes stay in that copy.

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

| Where to start | What lives there |
| --- | --- |
| [Rust](rust/) | [Desktop UI](rust/desktop/), [host](rust/host/) and [runtime](rust/runtime/). See [why there are two Cargo workspaces](docs/ARCHITECTURE.md#two-rust-workspaces). |
| [Worker](worker/README.md) | Supervised CPython execution, dependency locks and integration tests. |
| [Scripts](scripts/README.md) | Development commands, checks, test fixtures and release orchestration. |
| [Packaging](packaging/) | Platform-specific inputs for [macOS](packaging/macos/), [Windows](packaging/windows/) and [Linux](packaging/linux/). |
| [Assets](assets/) | Branding, fonts, icons and their licenses. The PDF renderer uses [these CJK fonts](assets/fonts/pdf/README.md). |
| [Documentation](docs/) | Current guides for the [desktop](docs/NATIVE_DESKTOP.md) and [host](docs/NATIVE_HOST.md), plus the [qualification archive](docs/evidence/README.md). |

See [CONTRIBUTING.md](CONTRIBUTING.md), [validation](docs/VALIDATION.md), and
[release management](docs/RELEASING.md). Report ordinary bugs through Issues with
redacted reproduction steps. For sensitive reports, use [SECURITY.md](SECURITY.md).

Original VARIANT-1 code is available under the [MIT License](LICENSE).
Third-party components retain their own licenses; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
