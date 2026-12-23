# Native desktop development

The Rust desktop provides the interface for source launches and [release packaging](RELEASING.md). It uses egui, winit and wgpu for the interface. On macOS it embeds WebKit as a child view for web pages.

Start with [first launch and model setup](desktop/start.md) or [compare an original profile and a trial](desktop/start.md#compare-an-original-profile-and-a-trial).
For service behavior and profile checks, see the [host guide](NATIVE_HOST.md).

## Work in a chat

| Task | Guide |
| --- | --- |
| Read the footer, check usage or export a saved context view | [Activity and saved context](desktop/activity.md) |
| Read long replies, steer a run, attach files, mention a tab or recover a reply | [Chat and attachments](desktop/chat.md) |
| Arrange panes, detach a chat, edit files, [review Git changes](desktop/workspace.md#review-local-git-changes) or use the terminal | [Project workspace](desktop/workspace.md) |
| Inspect agents, manage Python state and approve actions or changes | [Tools and approvals](desktop/tools.md) |
| Choose a browser, work with tabs and review downloads | [Browser controls](desktop/browser.md) |
| Configure speech, dictate a draft or play a reply | [Voice](desktop/voice.md) |

## Configure the app

| Task | Guide |
| --- | --- |
| Check your profile, set Mac startup options, check the version or quit | [App lifecycle](desktop/start.md#closing-the-app) |
| Connect a server, run a recipe or recover a local model | [Local models](desktop/models.md) |
| Manage secrets, API keys, endpoints and subscriptions | [Provider accounts](desktop/accounts.md) |
| Set up peers, search, messaging, plugins and MCP servers | [Integrations](desktop/integrations.md) |

## Develop and test

The [desktop crate](../rust/desktop) has its own workspace and lockfile. Run its checks separately from the root workspace.
See [Two Rust workspaces](ARCHITECTURE.md#two-rust-workspaces) for build targets and [Validation](VALIDATION.md#run-the-rust-checks) for the full test matrix.

- [Manual checks](desktop/manual.md) cover shortcuts, schedules, messages, project folders and browser tabs.
- [Run the local fixture](desktop/smoke.md) with a disposable profile. Use the [option reference](desktop/fixtures.md) to pick a scenario.
- [Stage a private build](desktop/staging.md) and [exercise an installed desktop](host/rollout.md).
