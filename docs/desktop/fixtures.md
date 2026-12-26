# Desktop fixture options

[Desktop guide](../NATIVE_DESKTOP.md) · [Desktop smoke tests](smoke.md)

- [Tools and permissions](#tools-and-permissions)
- [Chat, workers and replies](#chat-workers-and-replies)
- [Profiles, workspace and automations](#profiles-workspace-and-automations)
- [Models, accounts and providers](#models-accounts-and-providers)
- [Speech, messaging and peers](#speech-messaging-and-peers)
- [Browser selection, actions and images](#browser-selection-actions-and-images)
- [Launch options and captures](#launch-options-and-captures)

Choose a scenario for the local fixture. The harness uses a marked test profile. See the [build and launch instructions](smoke.md#run-the-local-fixture) before running a scenario.

## Tools and permissions

| Option | Coverage |
| --- | --- |
| `--tools` | Three scripted `ipython` calls in chat order A, B, A. Check unique execution IDs, persistent state, independent worker PIDs and ownership under the Rust host. Requires native host mode. |
| `--capabilities` | Includes the tool checks. Chat A reads a Unicode file in two ranges across turns. B awaits a command using `/usr/bin/printf`. The test compares hashes, worker generations and inventory IDs. |
| `--tool-catalog` | Run the native capability scenario with a disposable profile. Cancel the first review, then reset during idle Python if the host supports it. Verify continuity in chat A, then simulate an incompatible catalog for A while the app is stopped. Relaunch, update and reset A, checking both saved revisions and the untouched history of B. Includes `--relaunch`. Run separately from the model picker scenario. |
| `--catalog` | Load 403 model entries across two loopback providers. Use keyboard navigation, provider and text filters, favorites and recent choices. Change the default after sending a message, then check the original chat, the new chat and persisted choices after relaunch. |
| `--manage` | Rename, pin, archive, restore and assign a temporary project folder to the second chat while the first stays selected. Find a message by its text, clear search and verify the folder, name and pin after relaunch. Run separately from the tool scenarios. |
| `--plugin-review` | Open an inert installed plugin and inspect a local fixture folder. Decline both reviews and compare package records after each exit. |
| `--mcp-grant` | Cancel the first credential review, then connect to a loopback server with a generated header value. Disconnect, remove the server and verify the empty list after relaunch. Check the disposable profile for both credential inputs. The fixture only initializes the server and makes no tool calls. |
| `--patch-review` | In a disposable project, approve a replacement, a Unicode filename and an empty file deletion together. Dismiss a proposal in another chat with Escape and decline a third. Verify file contents, worker isolation and that a private marker in the diff stays out of model requests. `review.png` contains only the synthetic preview. Requires the native Rust service. |
| `--worker-review` | Use a disposable paused task across four launches. Change its Python assignment while stopped, cancel one review, confirm a fresh review and verify the saved task stays paused. Only the explicit manual run may reach the loopback provider. Requires the checkout’s Python test environment. |
| `--desktop-review` | With the driver disabled, decline three synthetic window searches across two chats using the Decline button and Escape. Check that the private reviews stay out of model requests, then relaunch. Run separately with the native Rust service. |
| `--desktop-status` | With the native Rust host, open Desktop control in Settings, check the disabled driver state, refresh, close and continue with both chats. The harness disables the driver and never requests system permissions. |

## Chat, workers and replies

| Option | Coverage |
| --- | --- |
| `--runtime` | In chat A, verify input drops from 62,368 to 4,354 tokens on a 1,048,576-token window. Enable Mutation after the turn. Check that chat B is still off and uses a separate 32,768-token window. With `--relaunch`, confirm the saved setting in A and switch it off. Uses a disposable profile with no tool authoring requests. Run separately from tool, browser, catalog, chat management and automation scenarios. |
| `--turns` | With the native Rust service, pause a turn, remove one queued instruction and send a follow-up followed by a higher-priority steer. Verify their delivery order, stop a second turn and continue its held message exactly once. Open the goal editor with `/goal`, run a goal to its budget, relaunch and clear it from the current goal button while preserving its transcript. Run separately from other chat scenarios. |
| `--checkpoint-restore` | Save a Python checkpoint in a disposable chat, update its tool catalog and verify that the next command is blocked. Cancel one review, restore once from a fresh review, review closing the new worker, choose Back and verify that its process ID is unchanged before reopening the chat. The loopback provider and a local marker detect repeated calls. |
| `--continuity` | Cancel a change, save a checkpoint preference in one chat and verify the other still follows defaults. Insert a synthetic unsigned preference while the host is stopped, relaunch and check both cancellation and explicit reset. |
| `--summaries` | Stream two test chats over loopback, one with a reasoning field and one with a split `<think>` block. Check both alongside a separate summary. Verify live expansion, automatic folding, manual reopening and saved text after relaunch. |
| `--reply-confirmation` | Interrupt the completion status update after the answer and usage are saved. Defer the review, then refresh the status and verify a single charge and answer. |
| `--reply-recovery` | Interrupt the transcript write in one chat and final settlement in another. Relaunch, defer both offers and confirm each fresh review. Verify one copy of each answer and one usage record per original turn with no extra provider request. |
| `--direct-commands` | Send the status usage request and the retired memory command. Confirm that arguments stay out of the transcript after relaunch and neither command reaches the loopback provider. |
| `--attachments` | Drop text and a PNG, remove one file, send a separate file without a prompt and check chat isolation and restored labels. The fixtures run against a local synthetic provider without file picker or clipboard access. |
| `--history-pages` | Open a disposable 1,201-message chat, view and close an indexed match beyond 6,000 characters, continue to the first page and return to the latest page. Verify detached paging and that the draft survives docking without a model request. |
| `--external-context` | Review and cancel a capture, then save one view of two synthetic messages. Read, search and expand an entry, reopen the same view after restart and verify the stored transcript. |
| `--questions` | In chat A, answer a single-choice question, advance to a multiple-choice question and submit both answers. Skip the form in chat B, then check the original response in A. Earlier releases also ran this case against the Python service. |

## Profiles, workspace and automations

| Option | Coverage |
| --- | --- |
| `--terminal` | On macOS or Linux, open two chats in one disposable project. Search Unicode PTY output without sending the query. Exercise a pipe fallback, watch its output beside a process log, switch the active side and close the split without removing either session. Check cancellation and closing. Confirm the remaining test process exits with the host and only its output returns on relaunch. |
| `--get-started` | Choose **Continue setup** in an empty chat, follow the cloud provider guide to Accounts, review model setup options and explicitly run both Diagnostics reports. Relaunch and verify one empty chat, unchanged model settings and no credential creation or worker launch. |
| `--trial-profile` | Use a temporary profile and check the trial banner, paused schedules and Diagnostics. Verify that rejected paths leave the test directories unchanged. Set `VARIANT1_RUST_HOST_MODE=native-trial` for a source run. With `--bundled`, the harness passes the trial path to the executable. |
| `--chat-actions` | Open Agents, Message queue and Context usage. Verify that the draft and chat layout survive, then switch conversations. |
| `--chat-windows` | Send from a detached chat, focus it again, return a draft with an unsent attachment from one of two open windows and interrupt a window connection. Verify two turns across relaunch. |
| `--docking` | On macOS, detach an empty Browser, load a loopback page and dock it. Arrange the page alongside a chat, Files, Review and Terminal. Verify the live Log monitor, the five-window count and docking from the window menu. Compare drops with their previews, check WebKit bounds, cancel a move with Escape and verify per-chat browser isolation through relaunch. |
| `--changes` | Review both sides of a staged file, a Unicode path and an untracked file in a disposable project. Pin the diff, check its working counterpart, refresh and unpin it. Check chat isolation, reload, relaunch and unchanged file contents and metadata, including the Git index. |
| `--compare-profiles` | Create two stopped profiles with a single extra turn in the trial. Click **Compare**, check both warnings and all four history counts, then verify both folders stayed unchanged. Run separately with optional `--bundled` and `--captures`. No chat service or provider starts. |
| `--compare-profiles --verify-artifacts` | In the smoke driver, select **Verify saved file contents** and click **Compare**. Check a 13-byte file in both stopped profiles, an empty file added to the trial, the access grants and one automation result awaiting continuation. Capture the form, report, file counts and jobs. Neither profile changes and no automation runs. |
| `--files` | Open a file with a Unicode name in two chats sharing a disposable project. Preview Markdown beside the tree, open the editor and return to a project text search result by line. Check saving, line endings, conflict and quit prompts, then verify the saved contents on relaunch. On Windows, also check that the updated folder entry matches the saved file. |
| `--automations` | Create and rename a paused automation, then check its empty history. With `--relaunch`, open it from the other chat, confirm one manual run against the loopback fixture, verify the saved model and result, and delete the test automation. Run separately from `--manage` and the tool scenarios. |

## Models, accounts and providers

| Option | Coverage |
| --- | --- |
| `--existing-server` | Review a loopback fixture, cancel once, connect and disconnect, then relaunch. Check for exactly one anonymous model-list request and unchanged settings. |
| `--local-models` | Use `rustc` on PATH or set `RUSTC` to compile the loopback simulator. Cancel a load, reject a file changed during review, load the reviewed replacement and eject it. Review startup, go back and verify the preference stayed off. Check process cleanup and a passive relaunch. |
| `--engine` | On supported platforms, inspect the pinned build, open and dismiss the review and check the configuration again after relaunch. The smoke driver blocks installation and cancellation requests. |
| `--recipes` | With the same loopback simulator, edit a recipe, cancel a review, launch, restart, reject an old stop request, stop, create a second recipe, cancel its pending launch and remove it. Check private options, cleanup and relaunch. |
| `--hermes` | Exercise the same desktop provider controls with synthetic Hermes replies. The test leaves the installed helper and accounts untouched. |
| `--lmstudio` | Intercept both keyless and approved checks. Verify cancellation, the saved key review and a passive relaunch with synthetic metadata. |
| `--provider-keys` | Review, cancel, save, replace, add and remove synthetic keys. Source builds read the local host’s disposable inventory. Packaged tests use a simulated inventory. The harness intercepts every key change and verifies the provider settings file is unchanged. |
| `--foundry` | Review an example endpoint and model, cancel a key entry, then exercise saving and removing a synthetic key. The harness intercepts all changes and verifies the profile on relaunch. |
| `--ollama` | Read the desktop provider settings, intercept both explicit checks, and verify the model picker refresh and passive relaunch. No Ollama process or account is used. |
| `--google-account` | Inspect and remove a synthetic retired Google connection. No Google authentication, project enrollment or token use occurs. |
| `--workspace-account` | Review local removal of a retired OpenCode workspace sign-in and the remote revocation notice. The fixture never opens a browser or contacts Console. |
| `--custom-endpoints` | Read the local host’s reserved test endpoint, then intercept creation, editing, key changes and removal. Verify that provider settings stay unchanged across relaunch. |
| `--credential-access` | Read a fresh disposable profile, cancel a review, then exercise creation, reuse and disabling through intercepted messages. Verify that no key or access setting was written after relaunch. |
| `--accounts` | Read a passive status from a disposable native host. Exercise ChatGPT consent review, a private pending link, cancellation and disconnect, plus local removal of a legacy xAI login. The test intercepts account changes and never opens the link. |

## Speech, messaging and peers

| Option | Coverage |
| --- | --- |
| `--dictation` | Cancel a synthetic recording, review a second one and add the intercepted transcript to a draft. The test uses no microphone or transcription service. |
| `--voice-settings` | Cancel a speed review, save a new speed and verify it after relaunch. Open speech keys and cancel an empty-key review on source or verify disabled access when bundled. The local test service must receive no traffic. |
| `--spoken-replies` | On macOS with native services, enable speech for two chats, stop one reply, switch away from the other and disable speech. Relaunch to check the preference and confirm no replay. The loopback fixture returns silent WAV data. Test builds use an in-memory player without speaker access. Run separately. |
| `--messaging` | Check a disabled gateway with sample users, review each pairing action without saving, and verify unchanged settings after relaunch. |
| `--peers` | Read the current inbox, open another fixture chat’s history from Directory, return to the list, check an inactive bridge and reopen the inbox after relaunch. No preference writes or outgoing messages. |

## Browser selection, actions and images

| Option | Coverage |
| --- | --- |
| `--browser-selection` | With native services on macOS, start with a saved external default in a private profile. Check the settings and cancel a proposed default change. Switch only chat A to the built-in browser, retry its waiting command, cancel chat B’s command and check both choices after relaunch. Run separately. |
| `--managed-image` | With the optional Playwright runtime staged, preview only a local Chromium test page. Verify the image, cancel once, add it to the owning draft and remove it. Check that the page loaded once. |
| `--tab-image` | Detach the Browser with a local page open. Cancel a screenshot review while detached, check the empty draft and dock the live page from the window menu. Sample page metrics with inspection off. Jump to a visible heading from the local outline, check hidden content is absent, rotate the Mobile preview and verify WebKit bounds and zoom before resetting to Auto. Capture the page, cancel, invalidate the review by switching tabs, add to the draft and remove the image after checking chat isolation. No image is sent. |
| `--browser` | macOS only. Two tabs share one chat's test cookie. A third tab belongs to the other chat and has no cookie. The test switches chats and hides and reopens the panel. |
| `--agent-browser` | macOS only. Two CPython workers drive WebKit through the host. Check each page's owner, temporary storage, Unicode text, visibility, inventory and retention. Read a hidden tab, open another one, mark it for handoff, close a temporary tab and show the retained one. Earlier releases also ran this case against the Python service. |
| `--browser-input` | With the native Rust service, drive real WebKit controls on local test pages in two chats. Replace plain and rich text, clear an editor, send a key chord and click a control once. Check rejection after element replacement, a page undoing an edit, invalid input, fresh observations and interaction with a hidden tab. Can be combined with `--screenshots`. |
| `--page-actions` | Includes `--browser-input`. Test CSS waits, option selection by Unicode label and value, invalid options without input, and same-document and cross-document history in a hidden tab. Verify that a reload keeps the current tab selected. |
| `--browser-states` | Inspect 307 controls in WebKit. Verify checkbox, radio and tab state, disabled controls, password redaction, unique references, a changed selection and limits of three and zero. |
| `--browser-navigation` | Includes `--page-actions`. Follow a link and test keyboard navigation on a background tab. Check focus order, Unicode selection, a handled submit, a disabled submit and one GET and POST each. Verify stale references fail and the visible tab stays in place. |
| `--browser-history` | Includes `--browser-input` with the native Rust service. Request images with navigation, observation, edits and a hidden-tab click. The loopback model checks the color after each effect. Reuse a request key, reject a changed payload and verify one operation per effect in the owning chat without typed values or keys in history. |

## Launch options and captures

| Option | Coverage |
| --- | --- |
| `--screenshots` | Includes `--agent-browser` with the native Rust service. The loopback model checks that each explicit capture produces one PNG of the requested test page. The last capture targets a hidden tab while a different tab stays selected. |
| `--abrupt` | Terminate the test UI abruptly and verify that its owned host, tested workers and port record disappear. |
| `--relaunch` | Start a second UI with the same disposable profile. Verify transcript and route restoration without new model turns. Combined with the relevant options, also verify the three tool rows, selected browser tabs and fresh website data. |
| `--captures DIRECTORY` | Write welcome, model picker and conversation images from the native renderer. The question scenario adds a form image. The turn scenario adds the queue and saved goal. The runtime scenario adds the input breakdown in Context usage. The chat actions scenario adds Agents and the empty queue. Chat management adds dialog and search images. The catalog scenario adds favorites and new-chat selection images. WebKit draws separately, so its page content is absent from renderer captures. The browser tests check the live web views and local server visits. |
| `VARIANT1_NATIVE_BINARY` | Use an absolute path to a smoke-enabled desktop binary when using a different Cargo target directory or release build. |
