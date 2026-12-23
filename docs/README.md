# VARIANT-1 documentation

[Run from source](SETUP.md#run-from-source) or [start with the desktop guide](NATIVE_DESKTOP.md).
For commands in these guides, start at the checkout root unless a step specifies another directory.

## Use the app

- [Choose a model](desktop/start.md#set-up-a-model), [connect a provider](desktop/accounts.md) or [run a local model](desktop/models.md).
- [Work in a chat](desktop/chat.md), [arrange the workspace](desktop/workspace.md) and [check usage](desktop/activity.md).
- [Inspect a stopped profile](host/profiles.md), [try a copy](host/trials.md) or [plan a rollback](NATIVE_MIGRATION.md).

## Develop and verify

- [Architecture](ARCHITECTURE.md) explains process ownership and the [two Rust workspaces](ARCHITECTURE.md#two-rust-workspaces).
- The [host guide](NATIVE_HOST.md) covers startup, storage and requests. The [worker guide](NATIVE_WORKER.md) covers CPython dependencies, packaging and relocation.
- [Validation](VALIDATION.md) lists automated checks. For hands-on testing, use [desktop scenarios](desktop/fixtures.md) or the [test prompt bank](TEST_PROMPT_BANK.md) with disposable data.
- [Release preparation](RELEASING.md) covers current builds. The [evidence archive](evidence/README.md) links to dated Linux and Windows results.
