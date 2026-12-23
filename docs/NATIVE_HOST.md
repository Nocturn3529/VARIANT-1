# Rust host development

The source launcher uses the Rust desktop and Rust host. Rust owns the listener, storage, model loop and worker management. The model continues to call `ipython(category, code)` in a persistent CPython interpreter for its chat. Python code runs with the local user's privileges. Use trusted test inputs and a separate profile and project for experiments.

Start with [source setup](SETUP.md), then [launch the development app](host/startup.md#launch-the-native-development-app).
The [two Rust workspaces](ARCHITECTURE.md#two-rust-workspaces) have separate builds, locks and test commands.
For window controls and everyday tasks, see the [desktop guide](NATIVE_DESKTOP.md).

## Inspect a stopped profile

Quit the app that owns the profile before inspecting it. [Check the stored data](host/profiles.md#inspect-a-stopped-profile)
and [review what can run at startup](host/profiles.md#review-what-can-run-after-startup).
To try another build, [make a trial copy](host/trials.md#create-a-trial-copy), [verify it](host/trials.md#check-a-copy-before-a-trial)
and [compare the histories](host/trials.md#compare-chat-history-after-a-trial) before [returning to the previous app](host/trials.md#return-to-the-previous-app).

## Run the host

| Task | Guide |
| --- | --- |
| Start a matching desktop and host, choose the profile and recover after a crash | [Source launches](host/startup.md) |
| Read history, move a chat, inspect exit activity or export saved context | [Sessions and turns](host/sessions.md) |
| Choose a model, connect a provider or review a custom endpoint | [Providers and credentials](host/providers.md) |
| Manage local models, recipes, servers, benchmarks and usage | [Inference and telemetry](host/inference.md) |
| Connect messaging, search and peer services | [Integrations](host/integrations.md) |
| Review tool access, speech, desktop actions, MCP, changes and plugins | [Tools and permissions](host/tools.md) |
| Handle inline files, screenshots, tabs and browser ownership | [Browser sessions](host/browser.md) |
| Inspect child runs, automation schedules, Python checkpoints and interrupted jobs | [Workers and recovery](host/work.md) |

## Build, test and qualify

| Task | Guide |
| --- | --- |
| Prepare an installation and verify its contents | [Stage and inspect a build](host/staging.md) |
| Verify a private ZIP, install it and rehearse an update | [macOS builds](host/macos.md) |
| Exercise a local host, relocated browser, worker and rollback | [Account-free tests](host/testing.md) |
| Exercise a release on a desktop and review saved results | [Desktop rehearsals](host/rollout.md) |

For the worker contract, see the [CPython worker guide](NATIVE_WORKER.md). For packaged delivery, follow the [release guide](RELEASING.md).
The Apple Silicon macOS integration checks cover specific scenarios. Live accounts, audio playback, outstanding capabilities,
desktop parity and release packaging need their own qualification. See the [Windows x64 report](WINDOWS_NATIVE_QUALIFICATION.md),
[Linux x64 report](LINUX_NATIVE_QUALIFICATION.md) and [recorded evidence](evidence/README.md) for platform coverage and remaining gaps.
