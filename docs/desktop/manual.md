# Manual chat and automation checks

[Desktop guide](../NATIVE_DESKTOP.md) · [Desktop smoke tests](smoke.md)

- [Manual use](#manual-use)
- [Shortcuts and permissions](#shortcuts-and-permissions)
- [Automation schedules](#automation-schedules)
- [Search and manage chats](#search-and-manage-chats)
- [Models and messages](#models-and-messages)
- [Browser tabs and controls](#browser-tabs-and-controls)

## Manual use

For a separate manual profile, leave the smoke feature off. Set `VARIANT1_NATIVE_DATA_DIR` to a dedicated absolute path. The macOS default is `~/Library/Application Support/VARIANT-1 Native`. The profile includes local conversation data and browser addresses. Keep trials separate from regular profiles. Use the [local fixture](smoke.md#run-the-local-fixture) for a fully configured model without credentials.

```sh
VARIANT1_NATIVE_DATA_DIR="$HOME/.variant1-native-manual" \
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
cargo run --locked --manifest-path rust/desktop/Cargo.toml
```

A direct source build requires `VARIANT1_RUST_HOST`. The desktop locks
its profile, verifies the selected host and checks loopback health before
connecting. The host supervises per-chat CPython workers. Use a fresh
directory for a separate instance.

## Shortcuts and permissions

- Use **Cmd+N** for a new chat, **Cmd+K** to search, **Cmd+B** to toggle the list and **Cmd+,** for settings.
- **Settings → Desktop control** reads the driver’s installation status. On macOS the permission indicators show the last check for this installation. **Unknown** means the app has no result yet. Only **Request permissions… → Continue** asks macOS about Accessibility and Screen Recording. Refresh and reconnect read status only. Set `VARIANT1_CUA_DRIVER=disabled` to keep the driver off for the entire launch, including in a staged build.

Select the search icon in Settings to find a page by name or topic. If a page is unavailable, check its explanation before leaving the current page. Finish or cancel pending edits and reviews before switching.

In **Settings → General → Appearance**, choose **Compact** or **Comfortable** spacing, pick a **New chat canvas** and set **Motion** to **System default** or **Reduced**. The welcome scene also honors Reduce Motion in macOS Accessibility. The connected main window saves preferences for a regular profile. A temporary change lasts until you quit.

On macOS, **Settings → About → Reveal in Finder** opens the profile folder, the local models folder (`models/user`) or the plugin folder (`config/plugins`). A missing or unverified folder stays disabled. The app leaves the folders as they are.

## Automation schedules

- **Automations** lists schedules across chats in this profile. A new schedule starts paused unless you enable it. It keeps the current chat's model. Choose daily, weekdays, a day of the week, an interval of at least 60 seconds or a cron expression. Times are local. For an existing webhook with **Edit instructions**, you can change the name and prompt. Check the instructions before saving, especially if the webhook is live. Its address, trigger, model and enabled state stay the same.
- Choose **Pop out** to move Automations into its own window, then **Dock** to return. Both views use the same editor. When a completed run is available, the list shows its latest result and completion time. Open **Run history** for details.
- Use **All**, **Enabled**, **Scheduled** or **Events** to filter the list. The local time preview helps check daily, weekday and weekly schedules when the next time is unambiguous. Previewing a time leaves the schedule unchanged. The seven-day success rate covers only the history rows loaded in the list.
- Before editing, running, pausing, resuming or deleting an existing task, the native app checks that the saved task still matches the one you reviewed. If another window changed it, cancel the review, select **Refresh** and read the updated instructions and schedule. A task the host cannot verify stays read-only.
- If Python changed a paused task’s tool category, choose **Review category** in **Automations**. Compare the last accepted assignment with the current Python setting and the proposed result. A task with a Rust assignment keeps its Rust category and revokes prior tool grants. Otherwise it uses the saved Python category. **Confirm category** leaves the task paused and preserves the Python settings. The review expires after 30 seconds. If the task changes or the connection drops, review it again.
- Confirm **Run now** to run once, even while paused. The host can use tools with your account permissions. An accepted run can still fail. Open **Run history** and choose **Refresh** for the latest results. Pausing or deleting a schedule also requests cancellation of pending work.
- If the app cannot confirm **Run now**, select **Check run** under **Schedules**. This looks up the original receipt without starting another job. A missing receipt or an unknown outcome can mean work already happened. Review **Run history** before running again. Dismissing the notice or disconnecting forgets the lookup without cancelling the job.

## Search and manage chats

- Search matches chat titles, project names and saved message text. Press Escape to clear the query. Pinned chats appear first. Expand **Archived** to see archived chats.
- Choose **…** or right-click a chat to rename, pin, archive or restore it. You can manage a different chat without switching away from the one you’re reading.
- To delete the current chat, open **Manage chat → Review deletion…** in a regular native main window. Check the title, whether the choice covers a conversation or a branch, and the number of affected chats. Resolve drafts, open chat windows and pending work first. **Back** keeps the chats. Confirming hides those chats, closes their live tabs and retires related activity. Project files and saved browser history remain on disk. If the result or the next chat is uncertain, choose **Refresh chats** before taking further action.
- Use **Choose project folder** for the current chat or open another chat’s **Manage chat** dialog. Enter an absolute folder path or choose **Browse…** on macOS. Review the path, then select **Apply folder**. Changing or removing a project folder can restart that chat’s Python session and clear variables in memory.

## Models and messages

- Select the model in the composer to open the picker. Search by model or provider, then use the arrow keys and Enter or click a row. Select the star to save a favorite. The desktop keeps favorites and the last ten confirmed model choices in this profile.
- Select **ⓘ** beside the star, then **Compare with…** to search for a second model without switching the chat. Compare reported context, reasoning and vision support and local file size. File size measures storage. For measured generation speed and time to first token, keep **Overview** open. A reading appears only when it’s current and matches a single local model.
- With the native host, switching to a model with less room can take a few minutes. If needed, the current model makes one attempt to summarize older replies. That request can use provider tokens. The full transcript stays in the chat. If the conversation still won’t fit, the current model stays selected. The desktop never retries a switch automatically.
- Use the reasoning control beside a model to choose an effort level or turn reasoning on or off if the provider supports it. **Managed** and **Always on** indicate models without an adjustable control.
- Select **Change** next to **New chats** or **Automatic** to set the default for future chats. Existing chats keep their model. A local default requires a loaded local model.
- Enter sends a message. Shift+Enter inserts a newline. The stop control targets the active chat's run.
- Select **Context** or its percentage beside the model to see the latest request’s input. Before the first request, the panel shows the model’s context window if known. The percentage uses that window. The panel shows the reply reserve and remaining input space when available. The native host estimates **Messages**, **Tools** and **Other**. It includes the remaining categories in those totals and leaves their separate rows at zero. Different requests can include different tool results, so usage may fall even when all messages remain. Context usage lists cached tokens and a separate estimate for the next request when available.
- Use **Mutation** in the footer to let the agent create and update tools for the current chat. The host must allow authoring and confirm that the chat is idle. Turning it off keeps activated tools available. If a change is unconfirmed, choose **Chats and windows → Refresh chat** and check the setting in the footer.
- When an agent needs an answer, the chat shows a question above its composer. Choose an option, type a custom answer, or skip. A question mark identifies other chats waiting for input. The desktop checks outstanding questions on reconnect and never resends an answer automatically.

## Browser tabs and controls

- In the macOS browser, **+** opens another tab for this chat. Each chat has an in-memory WebKit data store for the lifetime of the app. Hiding the panel leaves pages alive. The profile remembers tab order, selection and eligible HTTP(S) addresses. URL fragments are removed and credentials and common authentication queries are excluded. Other paths and query strings can contain private information. Reopening the panel restores addresses without loading pages. Press **Go** to revisit one. Logins end on Quit.
- An agent opening a new page in the displayed chat reveals the browser. Reading an existing hidden tab leaves the panel hidden. Tabs shown to the user and pages marked for handoff or delivery survive run cleanup. Unshown temporary tabs are eligible for cleanup. Agents can list, open, navigate, select, read text from and close tabs in their own chat.
- With the native Rust service, `browser.read().elements` exposes controls on the current top-level page. A handle can click its element, replace editable text or send one supported key chord. Each handle belongs to one chat, tab, document and observation. Inspect again after navigation or a fresh read. WebKit dispatches events inside the page. Sites that require trusted hardware events may ignore them. Fill checks the field after the edit settles. The desktop never retries uncertain input.
- On macOS, an explicit agent screenshot request captures the specified WebKit tab, including when hidden. The image can go to the selected model provider. The desktop checks tab ownership and rejects a page change or resize during capture. It limits PNG output to 3840 × 2160 pixels and 6 MB. The capture excludes the rest of the app and the desktop.
