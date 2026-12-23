# Native desktop development

The Rust desktop is the default for source launches and [release packaging](RELEASING.md). It uses egui, winit and wgpu for the interface. On macOS it embeds WebKit as a child view for web pages. Published Electron packages keep their existing launch path.

The desktop crate has its own workspace and lockfile under [rust/desktop](../rust/desktop). Run its checks explicitly. A build of the root workspace only builds the host and runtime components.

## Try the native desktop

Follow the [source setup instructions](NATIVE_HOST.md#launch-the-native-development-app), then run `cargo native --check` from the checkout root. This checks the worker and builds the desktop and host without opening a profile. Use `cargo native`, `npm start` or `npm run dev` to launch. Unless you supply a profile path, the app uses its dedicated native profile.

To try an existing profile, quit the app that owns it, [make a copy](NATIVE_HOST.md#create-a-trial-copy) and [verify it](NATIVE_HOST.md#check-a-copy-before-a-trial). Keep the copy outside the checkout and separate from regular app profiles. Use `cargo native --trial-profile "/absolute/path/to/copy"` for [each trial launch](NATIVE_HOST.md#open-a-copy-with-background-work-paused). A regular launch can start scheduled work.

The connected trial window shows **Trial profile · Background jobs paused**. The copy is writable. Check the selected model, project and tool access before sending a message. Explicit actions can still contact a provider or change files. Disconnecting clears the strip.

**Returning to Electron** opens its usual profile. Changes made in a native profile or trial copy stay there. Quit the native desktop first. If you worked in a trial, keep both profiles and [compare history and receipts](#compare-an-original-profile-and-a-trial) with both apps closed. Check which messages or actions already went through before trying again. When ready, run `npm start -- --electron` in a shell with the Rust selectors unset. This does not select the trial copy or merge changes.

### Compare an original profile and a trial

Quit both apps and stop any hosts using either folder. From the checkout, run `cargo native --compare-profiles`. For an installed build, run the desktop executable with `--compare-profiles` as its only argument. The comparison window opens without starting a chat or reading either profile.

Choose **Installed Electron** for the installed app’s data folder or **Standalone** for a separate profile. When running from source, **Development checkout** uses the checkout as the original. Enter the full local paths to the original and trial folders or select **Choose…** beside a field. On [Windows and Linux](#select-a-folder-on-windows-or-linux), open a starting folder and choose **Use folder**.

Select **Compare** to [check history and receipts](NATIVE_HOST.md#compare-chat-history-after-a-trial) and test upgrades on temporary copies. For a deeper check, first select **Verify saved file contents**. This option starts unchecked and resets if you change either folder or the original profile type. It reads indexed files in both profiles to check their sizes and SHA-256 hashes, which can take longer. **Cancel** stops the check.

Read each profile’s warnings. **Retained** counts records from the original that the check verified in the trial. **Extra in trial** counts records absent from the current original. The check cannot tell you when an extra record was created or confirm delivery. A successful comparison leaves both profiles separate. Check again after either profile changes.

With file verification enabled, **Saved file contents** shows how many unique files and bytes the check verified in each profile using the indexes after a simulated upgrade. An empty file still counts. A missing index is reported separately. If the original had an index, the table below compares file and access records as they were stored before the upgrade. Their counts can differ from the unique file counts. The [offline command with `--verify-artifacts`](NATIVE_HOST.md#inspect-a-stopped-profile) runs the same file check.

**Jobs to review** shows tasks that may belong to the previous host or have an uncertain owner. The counts come from a recovery simulation for each profile. Each job appears in one category for that profile. A first attempt has yet to start, a continuation keeps an existing attempt and a retry starts a later one. All three can include jobs scheduled for the future. Held jobs include paused, busy or blocked work.

The comparison starts no jobs. A profile with no reported counts may still have other queued work. Check readiness and delivery separately before resuming work in either app.

## Set up a model

In an empty chat without an available model, choose **Set up a model**. You can return to **Settings → Get started** from the main window at any time. In a narrow window, use the menu at the top of Settings to switch sections.

- For a provider account, choose **Open Accounts**. Review **Credential access → Model providers** and restart the app if you change access. Sign in or save a key in this profile. The guide does not import sign-ins from other apps.
- For a model on this computer, choose **Browse local models**. Check llama.cpp under **Engine…**. To add a model, put a supported GGUF file in this profile’s `models/user` folder, refresh the list and load the model.
- For a server already configured in the profile, choose **Review existing server**. This reads the saved settings without contacting the server. Connecting the current chat requires a separate confirmation.
- Choose **Open model picker** to select a model for the current chat. Dock a detached chat first.

Opening the guide uses the current chat’s model information. It does not sign in, download a model, change defaults or send your draft.

Launching the desktop again with the same profile and host mode asks the existing main window to come forward. Your operating system decides whether it gets focus. The second launch sends no arguments or chat input and starts no additional host. If the profile is open in another mode, quit the first app before switching modes. If the window does not respond, check the existing app before trying again.

## Closing the app

On macOS and Windows, turn on the shortcut for this launch under **Settings → Workspace → General** in a regular native profile. Use **V1** in the Mac menu bar or the VARIANT-1 icon in the Windows notification area. **Show VARIANT-1** restores the main window. **Settings** and **Live Logs** open their pages when no edit or decision needs attention. **Quit VARIANT-1** uses the same checks as closing the window.

**Live Logs** in the regular main window keeps the last 128 connection and reply events in memory. Times start at the first connection. **Copy summary** copies the times and event labels. **Clear list** clears this window’s list. Chat contents and server log text stay out of the summary.

### Choose how the Mac app starts

The app normally starts with a window. In a regular Mac app bundle using its standard profile, go to **Settings → Workspace → General → Startup** and choose **Read startup settings**. Review each change before confirming it.

- **Open at login…** requests registration for this app on macOS 13 or later. Check **System Settings → General → Login Items** if approval is required, then choose **Refresh startup settings**. **Remove from login items…** leaves the current session running.
- **Start hidden…** starts future launches of this copy in the menu bar. The host still runs and enabled schedules can run. Use **V1 → Show VARIANT-1** to bring back the window. **Start with window…** restores the visible startup choice. Changing window visibility leaves the login setting alone.

### Check the version

**About VARIANT-1** shows the version verified at connection. Use **Copy release page address** or, on macOS, **Open releases in browser** to review available builds. Check which desktop a release contains. Opening the page does not download or install an update.

Closing the main window or using the quit shortcut checks for unsent drafts, open edits and pending work across chat windows. Supported native hosts also report activity across the profile. Older hosts and compatibility modes rely on local checks. An idle app closes without a prompt.

If work is present or the activity check fails, choose **Keep working**, **Minimize** or explicitly quit. Minimizing leaves the app running. Quitting discards unsaved work and can interrupt tasks. Requests already sent can still take effect. Wait for file operations to finish before quitting. A forced exit can bypass this check. Closing a detached chat window docks that chat.

## Check this profile

Open **Settings → Workspace → Diagnostics** in the main window and choose **Run checks**. The profile and model runtime reports list findings and suggested fixes. The checks read local settings without contacting providers, starting services or changing the profile. After making a change, choose **Run checks** again to update the reports.

## Use the footer

Footer tools leave the right panel and its open files in place. In a narrow window, hover over a footer icon to see its name.

- **Overview** opens over the workspace. Choose **Inference**, **System**, **Cloud** or **Models**. Use the pop-out button to keep Overview visible in a separate window and the dock button there to bring it back.
- **System** shows the last 60 seconds of samples while Overview is open. Hover over a chart to inspect a sample. The VARIANT-1 share is included in the total. On a Mac without disk activity percentages, the disk chart shows read and write throughput. A dash means the device or host did not provide a measurement.
- **Log monitor** opens a separate window for the same session events as **Live Logs** in a regular native profile. Filter the list, wrap lines or pin the window. **Copy** copies all event labels and times. **Clear** clears the shared in-memory list.
- **Cache** opens the current chat’s runtime details. Warm means the last measured request reused prompt tokens. Cold means it reported zero. A dash means there is no current measurement. Choose **Manage kernels** in the main window to see live Python sessions and the current chat’s Python controls.
- **Mutation** changes tool authoring for the current chat when the host allows it. The version at the far right opens **Updates** for manual release checks.

## Check usage

Open **Settings → Workspace → Usage** in the main window to read this profile’s totals for today in UTC. Select **7 days** or **30 days** for a longer range through today. **Refresh** reads the report again. Only reported tokens count toward totals. A partial cost includes known prices only. Warnings about unconfirmed totals or ledger failures apply across the profile since launch.

The recent list shows this chat’s requests among the last 32 held in memory across all chats since launch. It is independent of the date range and clears on restart. Opening Usage does not contact a provider.

Choose **Performance…** for a snapshot of system CPU and memory and the last five minutes of local llama.cpp activity. The report includes up to 512 finished requests across chats since launch. Output tokens and timings cover successful requests only. **Refresh** takes another reading. **Back to usage** returns to the profile totals.

## Inspect saved context for this chat

In the main window, open **Settings → Workspace → External context** to list this chat’s saved views. Choose **Capture view…** and review what will be saved before choosing **Save view**. The view keeps retained chat messages, Python cells and snapshot metadata in this profile. A trial saves to the trial copy. **Capture latest…** saves a separate view and keeps the earlier one intact.

Open a view to see its counts. Choose **Read entries** to browse in capture order, or filter by kind and choose **Search view**. Search covers retained text and snapshot metadata. For a cell, inspect source, result, text or output separately. **Next text** continues long entries. These controls send no prompt and run no commands. If a save is unconfirmed, reload the list to check whether it succeeded.

### Export a saved view

When the native host supports export, open a saved view in the main window and choose **Export view…**. Select Markdown or JSON Lines and enter the full path to a new file, including its extension. Use an existing folder outside the active profile. On Windows, use a local drive. Choose **Review export** to check the chat, saved view, format and exact destination. **Back** lets you change the choice. Only **Create file** requests a write. Existing files stay unchanged.

The file covers the entire saved view, including entries outside the current filter. Retained messages, Python cells and snapshot details can contain private information. Referenced binary files are omitted. A trial also writes outside its copy, so removing the trial leaves the exported file in place.

The host reports the saved path, byte count, SHA-256 and any unavailable text parts. On macOS, paths under `/tmp`, `/var` and `/etc` may appear under `/private` in the report. If confirmation is lost, inspect the chosen destination before starting a fresh export. The app never retries an export automatically.

## Read and copy replies

Assistant replies can include headings, lists, tables and code blocks. **Show source** switches to the original text and **Show formatted** switches back. Use **Copy code** for a code block or **Copy response** for the original reply. **Copy so far** copies the text received up to the moment you click.

## Read a long chat

Choose **Earlier messages** above the conversation to view the preceding page in the main or detached chat window. The range shows where you are in the conversation. **Back to latest** returns to the newest messages. Reading older messages leaves the draft and model context unchanged.

To inspect a search result, select the chat in the sidebar, then choose **View match** above the conversation. A read-only excerpt shows the matching message with up to two messages on each side. Long excerpts show the visible character range. **Close match** returns to the same page. This read leaves the draft and model context unchanged. Title-only matches and results without a verified message reference keep the usual chat navigation.

If the history changes or the connection is interrupted, choose **Reload history** when prompted. A message that exceeds the view’s size limit is marked in place. Its saved contents stay intact.

## Control a running chat

In an idle chat, send `/system-status` to check the local system without selecting a model. `/remember` is retired. The app omits arguments to either command from the chat. If the host can’t confirm that a turn was saved, check its history before sending the message again. VARIANT-1 won’t automatically repeat the turn.

With the native Rust service, type above the model picker during a turn. Press Enter or click **Steer** to prioritize an instruction at the next step. **Follow up** waits for the current response. **Pause** takes effect between steps, so a running request can finish first. **Resume** continues the same turn. Use **Stop** to end it. Open **Queue** above the composer or **Chats and windows → Message queue** to remove a waiting instruction or explicitly continue one held after Stop. Each chat has its own queue. When delivery is uncertain, the desktop checks the original ticket with the host without submitting the text again.

Use **Goal** beside the send button or **Chats and windows → Chat goal** to set an objective for an idle chat. An optional token budget is checked between requests, so the last request can exceed it. Pausing a goal holds future turns. Editing, replacing and clearing a saved goal require a separate confirmation. Clearing the goal keeps the conversation.

In the main window, type `/goal` to open the goal editor, or send `/goal` followed by an objective to start a goal directly. If the chat already has a goal, review the replacement first. Wait for any active turn and queued messages to finish. Send attachments and mentions separately. The composer keeps the draft until the service confirms the goal, and keeps any edits you make while waiting.

In a native chat, select **Context** or its percentage beside the model and see **Session budget** to check recorded tokens, provider calls, cost in USD and wall time in seconds. A saved session limit applies separately from the goal’s token budget. Recorded totals can include child tasks. A missing measurement means the usage is unknown.

A reached limit, pending child usage and a saved hold appear separately. A hold can remain even when the visible counts are below the limits, for example if a provider did not report a measurement. An invalid budget gets its own warning. After a turn or a refusal, select **Refresh usage** when the chat is idle. Refreshing reads the current values without changing a limit, sending a draft or resuming held work.

For a cloud reply with a public provider summary, expand **Reasoning summary** in the chat. Each update replaces the earlier version for that step. Completed summaries are available when you reopen the chat. The desktop ignores untyped and private reasoning fields.

## Attach files to a message

Drop UTF-8 text files, PNGs or JPEGs into an idle chat. You can also use **+ → Choose files…**. On Windows and Linux, enter a full local folder path, choose **Open**, select the files and choose **Attach** with the selection count. Use **Up** to go to the parent folder. Review the filenames and remove any file by clicking its chip. Send with a prompt or send the files alone. The draft stays with its chat until you send it or quit. The app reads each file when you add it. Remove and add it again to pick up edits.

To add a clipboard image, focus the message box and paste an image with Command-V on macOS or Ctrl-V on Windows and Linux. When the desktop receives image data, it creates a PNG in the draft. On macOS, **+ → Paste PNG image** also reads a PNG directly. Check the attachment before sending.

On Windows, choose a regular file from a local drive. Files on network shares, links and files inside linked folders are unavailable. If needed, make a local copy in a regular folder before attaching it.

The selected model receives the file contents. Check that you can share them with that provider. This flow keeps the file path local and sends the contents inline, without placing a copy in the project. Chat history shows the filenames. Normal provider and logging policies still apply.

Choose up to eight files with distinct names, including up to four images of 6 MB each. Each image must fit within 16,384 pixels per side and 48 megapixels. The combined text allowance is 100,000 characters including file labels, with 512 characters reserved per image. The entire encoded message must fit within 16 MiB.

This requires a native host that advertises inline attachments for the session. Send files in a new turn. Local commands, queued messages and steering do not accept them.

## Mention a peer or tab in a message

In a regular native main window, open an idle chat and choose **+ → Mention a peer…**. Search the directory, check the exact name and peer ID, then choose **Add to draft**. The selected model receives the name and ID when you send. A mention does not contact the peer or read its messages.

On macOS, choose **+ → Mention a tab…** to select a loaded page from this chat’s built-in browser. Check the full address for private information before choosing **Add to draft**. Sending shares the title, address and tab ID with the model, which can request to read that page. The reference stays in chat history. Closing, navigating or reloading the page invalidates the draft reference even if the address looks the same. A managed browser tab cannot be mentioned.

You can include up to eight mentions alongside files. Select a mention to remove it. If a mention changes, a draft is restored after a refusal, or the connection or window owner changes, remove the expired mentions and choose them again. Sending is always a separate action.

### Add an image from a browser tab

On macOS, open **Browser** next to its chat in the main window. Wait for the page to load. Choose **Capture visible tab…** in the browser toolbar or from **+** in the composer. Review the site, chat and visible page image. **Add to draft** attaches the PNG without sending it. Select **Cancel** to discard it. The preview expires after one minute and closes if the tab, page or chat changes.

The browser toolbar also offers **Copy URL** and **Find in page**. **Automatic** fits the page to the pane. **Desktop**, **Tablet** and **Mobile** fit a selected aspect ratio inside the pane and let you adjust page zoom. These presets do not emulate another device.

For a managed browser on macOS, use **+ → Review managed tabs…** in the idle chat that owns the browser. The list shows the site for each open web page. Opening the list leaves the browser as it is. **Preview…** captures that tab’s visible page. **Add to draft** checks the tab and image again. The tab list and preview each expire after 30 seconds. If the page or chat changes, start a new review.

The filename contains no page title or address. Check for sensitive information visible in the image before sending. Capturing the tab does not take a desktop screenshot.

## Finish saving an interrupted reply

If the host kept a completed reply after an interruption, open that chat and choose **Review reply**. The review explains whether the reply needs to be added to the conversation or is already visible. **Finish saving** completes the original save without resending your message or running tools. When the reply is already saved and only its completion status is missing, choose **Refresh status**. The existing reply and usage record stay intact. **Later** leaves the review pending. You can keep editing a draft during review.

If the save is unconfirmed, choose **Check status**. After switching chats, reconnecting or letting a review expire, check the current offer again before confirming.

If the task cannot resume here, [check the profiles before switching back](#compare-an-original-profile-and-a-trial). Electron may have an earlier version of the chat. A saved receipt alone cannot confirm an external action. Check delivery at the destination and keep both profiles. Never replace a newer profile with an older copy.

## Arrange the workspace

Open **Project files**, **Review changes**, **Browser** or **Terminal** from the top bar where available. Each panel opens once and follows the selected chat. The panel heading shows its chat. Use the × in a heading to hide that panel.

Choose **Hide right panel** to put the tools away together. **Show right panel** restores them, or opens Files if none are open. The shortcut is **Cmd+Option+B** on Mac and **Ctrl+Alt+B** on Windows and Linux. Your edits and running terminals stay open.

Drag a heading to a side edge to place the panel in a column, or to the top or bottom of another panel to stack them. Drop in the center to swap positions. The white outline shows the resulting bounds. Release outside the workspace or press Escape to cancel. If a move would leave too little space, no outline appears and releasing leaves the layout unchanged.

Drag a divider to resize adjacent panels. Double-click it to reset the split. Use the heading controls to maximize one panel or minimize it to the bottom of the workspace. Select a minimized panel to bring it back.

Open **Workbench layout** to choose **Split panels**, **Tabbed panels** or **Reset panel layout**. When a split no longer fits, tabs appear automatically. Widening the window restores the split. Customized layouts follow their chat during this session. The native desktop starts with the chat alone on the next launch.

### Use chat actions

Open **Chats and windows** in the top bar. Under **Current chat**, select **Chat goal**, **Message queue**, **Agents**, **Tool catalog** or **Context usage**. Each opens a focused dialog over the workspace. Close it with × or Escape to return to the same draft and panel layout. Availability depends on the host and the selected chat.

Choose **Refresh chat** from the same menu to check token usage, Mutation, the queue and goal status. Use **Cache → Manage kernels** in the footer to check Python sessions.

### Open a chat in its own window

On a native host that supports chat windows, open the left sidebar, select **…** beside an idle chat’s name and choose **Detach chat**. The chat, draft and unsent attachments move together. Selecting that conversation again brings its existing window forward. You can open another chat in the main window or detach a different conversation.

Use **Dock chat** or close the chat window when idle to return it. If a reply is running, let it finish or stop it first. Dock the chat to change models, use dictation or manage turn controls.

If ownership is uncertain, choose **Check status**. A connection loss returns unsent text and attachments to the main window when possible. Check the conversation before sending anything again. The app never automatically resends a message or reopens detached windows after a restart. Unsent drafts live in memory until you quit.

## Project files

When a chat moves between Windows and macOS or Linux, the saved folder may belong to the other system. Open the chat in the main window and select **Choose a local folder** in the sidebar or **Folder…** above the composer. Your draft stays in the composer until you send it. Finish any turn, resolve queued input and save or discard file edits. Enter the full path to an existing local folder and choose **Apply folder**. This changes the workspace for this chat and can restart Python. No files are copied. If another window changed the folder, select **Refresh project** and check the current location before choosing again.

Open **Project files** from the top bar. Choose a project folder for the current chat if needed. Expand a folder to list its contents. **Filter loaded files** searches the entries already loaded into the tree. Select a file to open it or switch to its existing tab. Select **Files** to return to the tree. Each chat keeps its own tabs, even when two chats share a folder.

Right-click a file or folder to copy its relative or absolute path. To add a supported file to the current draft, Shift-click it or choose **Attach to chat**. This uses the saved file on disk. Save any edits you want to include first.

On macOS, right-click an entry to **Reveal in Finder** or choose **Rename…**. Close tabs for the file or for files inside the folder before renaming, including in other chats. Enter a new name in the same folder and confirm with **Rename**. A rename cannot replace an existing entry.

On Windows, enter the full path to a local project, such as `C:\Projects\Notes`. Network paths and linked files are unavailable. If a save cannot be confirmed, keep your draft and check the file and any named backup before trying again.

Use **Save** or press Command-S on macOS or Ctrl-S on Windows and Linux while editing. **Reload** reads the file again when there are no unsaved edits. If the file or its folder changed on disk, the editor keeps your draft so you can copy it before reopening the file. If another program replaced the file, close its tab, refresh the folder and open the replacement. Hiding the Files panel leaves tabs open. Closing a changed tab or quitting asks before discarding edits. Unsaved drafts live in memory and cannot survive a forced exit.

This editor opens existing UTF-8 text files up to 512 KiB. It skips symbolic links and refuses hard-linked files, privileged files and binary content. Each chat and project can have up to 16 open tabs.

For Markdown, choose **Preview** to see the current draft without saving it. Switch back to the editor to make changes. PNG and JPEG previews offer **Fit** and **Actual**. Actual size maps one image pixel to one screen pixel. Images are limited to 6,000,000 bytes, 8,192 pixels on either edge and 16,777,216 pixels total. Animated PNGs are unsupported.

### Select a folder on Windows or Linux

Choose **Browse…** in **Manage chat** or **Choose…** beside a profile path in **Compare profiles**. Enter a full path and select **Open**. Windows accepts local drive paths such as `C:\Projects`. On Linux, opening a mounted location can contact its storage provider.

Select a folder to open it or **Up** to see its parent. The picker checks up to 4,096 entries in one folder and skips links. You can always type the path directly. **Cancel** leaves the field alone. **Use folder** fills the field after checking that the folder still matches. Review the path, then select **Apply folder** or **Compare**.

## Review local Git changes

Choose **Review changes** in the top bar. The chat must have a project at the root of a local Git repository or linked worktree. **Uncommitted** includes both **Unstaged** and **Staged**. Pick one group or use **Filter changed files** to narrow the list by path. A file with edits on both sides appears once in each group.

Select a file to see its diff and line counts. Select a hunk heading to collapse or expand it. **All changes** returns to the list. **Refresh changes** reads the project again. Moving to another chat clears the previous review, even if both use the same project. Select **View** to inspect the new chat’s project.

Select the branch name or **Uncommitted → Branches & commits…** for history. Search **Branch** for a local or remote-tracking branch, then choose **Base**. When available, Review suggests the local remote HEAD or a repository-local default branch. **All commits** shows the net diff from the common ancestor to the selected branch. This leaves your checkout unchanged. A comparison needs one common ancestor and a full local history.

Browse **Since common ancestor**, **Full branch history** or **All branches**. Select individual commits or Shift-click a range, then choose **Compare selected**. Each commit contributes its own edits against its first parent, including edits later undone. A root commit compares against an empty tree. Filter by path, open a file and choose how many lines of context to see. **History** returns to your selection. **Changes** returns to the working tree. Refreshing branches resets the selection.

Review is read-only. It runs the system Git executable on demand using a private temporary copy of the index. It skips submodules, hooks, custom filters, external diff tools and personal Git settings. This can change how files with filters or global ignore rules appear. Uncommitted renames appear as separate additions and deletions. Review does not include unsaved drafts or fetch remote updates.

On Windows, use a local drive and the standard Git for Windows installation under `Program Files\Git\mingw64\bin`. Per-user and portable installations may be unavailable. For a linked worktree, check the recorded paths in both directions. If your checkout uses line-ending conversion, compare the result in Git for Windows before acting on unexpected differences.

The panel loads history in pages of 50 up to 10,000 commits, with up to 200 distinct tips in **All branches**. Select up to 100 commits at a time. The panel supports up to 2,000 changed entries per comparison and UTF-8 previews up to 512 KiB per file. Binary files, conflicts, nested repositories, oversized output or a changed index can require review in Git.

## Use the terminal

With the native Rust service, open **Terminal** on the top bar to see the current chat’s terminal sessions and process logs. Opening the panel only reads status and output. Older hosts that can’t verify the process ID and revision allow read-only access. Choose **Open terminal** or **+** to start a shell in the chat’s project folder or workspace. Switch sessions using the numbered buttons on the left. Hover over the folder name for its full path.

The session shows **PTY** for a pseudoterminal or **Pipes** when the host uses pipes. Type one line and press Enter or select **Send**. Commands run with your account permissions. Avoid entering secrets because commands and output may be saved. Pipes and process logs use plain text. The panel loads the last 64 KiB when you select a session and retains up to 192 KiB of recent text.

For a live PTY owned by this chat on a host with guarded input, click the terminal screen to type directly. Arrow keys, function keys, Tab, Escape and Control shortcuts go to that session. Drag to select text and use **Copy**. Review a multi-line paste before sending it. The limit is 16 KiB. The desktop normalizes line endings, respects bracketed paste when requested and never appends an extra Enter.

The screen handles colors, cursor positioning, erasure, scroll regions, alternate screens and basic Unicode widths. Mouse reporting, automatic replies to terminal queries and clipboard changes requested by program output are disabled. Resize explicitly when needed. If you switch chats, lose ownership or see an unconfirmed write, inspect the output before typing again.

**Interrupt** signals the selected session immediately. **Close…** for a terminal and **Stop…** for a process require confirmation. **Hide** leaves running sessions alone. Switching sessions clears unsent text. If you lose the connection, check **Refresh** and the session’s output before trying again. Reconnecting never resends input. After quitting and relaunching you can review retained output from stopped sessions.

When **Resize…** is available, check the selected terminal’s process ID and current size. Set the new columns and rows, then select **Resize**. Programs may redraw their output. **Back** cancels the change. Moving the panel or resizing the app leaves the terminal size alone. If the change is unconfirmed, use **Refresh** to check the size before trying again.

## Inspect child agents

Open **Chats and windows → Agents** in the current native chat, or select **Agents** in a detached chat. The list shows up to 100 child agents, including nested agents and blocked outcomes. Select **Inspect** to read an agent’s task, reported outcome and up to 50 recent operations. The report comes from the agent. Verify important results independently.

**Native tool receipts** shows up to 50 tool requests from the selected agent’s current run, newest first, when the host can verify them. Each row shows the tool and its status. **Pending** means no final outcome was recorded yet. **Effect unknown** means the host could not confirm what happened. Missing receipts do not establish that a tool was unused. Inputs and results stay out of this view.

Use **Refresh list** after an update. Details are unavailable during cleanup. These views cannot send instructions or change a run. Select **Chat** in a detached window to return to the conversation.

## Choose what Python saves

Open **Cache → Manage kernels** in an idle chat on the native Rust service. **Use app defaults** follows future default changes. **No checkpoints** disables saving and automatic restore. **Save checkpoints** saves eligible variables locally when Python closes. **Save and restore** also tries to restore them the next time Python starts. Review the choice and select **Apply settings**. Existing checkpoints remain in place.

If the host can’t verify the saved settings, it disables both options. When **Review reset…** is available, review the affected chat and select **Reset settings** to save both options as off. You can then choose a different setting. Changing chats, starting a turn or losing the connection cancels the review. Use **Refresh** to check again if a review expires.

Automatic restore requires the same Python patch version and platform. If a mismatch blocks a cell, the cell hasn’t run. Keep the stopped profile copy and reopen it in the original environment to recover your variables. To start empty, choose **Save checkpoints** or **No checkpoints** under **Cache → Manage kernels**, select **Apply settings** and submit the cell again. A later checkpoint can replace the saved one.

### Check recent Python cells

In the main window of a regular profile, open **Cache → Manage kernels → Recent cells…** to check the last 20 recorded cells for this chat. The newest appears first. Each row shows the process generation, execution count, outcome and timing when available. The list omits code and output. Use **Refresh** to check again.

When available, **Review interrupt…** lets you request that the current Python cell stop. The chat turn can continue. If the cell takes too long to stop, Python may exit. **Review restart…** closes an idle Python process after confirmation. The next Python call starts a new one. Closing Python stops its background work and can lose variables even with checkpointing enabled. Check the process and generation before confirming. **Back** cancels the review. If the outcome is unclear, check the process and refresh Recent cells before trying again.

### Close an idle Python process

In the main window of a regular profile, open **Cache → Manage kernels** for an idle chat. Use **Refresh** to check the process. Choose **Review close…** to verify its process ID, generation and history sequence. **Back** leaves Python running. **Close Python** stops the process, including background work. You may lose in-memory state even if checkpoints are enabled. The next Python call starts a new process. If closing is unconfirmed, refresh to check the current process.

### Restore a checkpoint after changing tool catalogs

If Python couldn’t load a saved checkpoint after a catalog update, open **Cache → Manage kernels** for that idle chat in the main window. **Review checkpoint…** appears when the host verifies the mismatch and no Python session is running. Compare the two catalog IDs, the saved and proposed session generations, and the counts of saved and excluded values. The review expires after 30 seconds. Switching chats, closing the inspector or disconnecting discards it.

Choose **Restore values** to start a new Python session with compatible values. Python won’t rerun earlier commands or tool calls. The result counts restored and skipped values from the saved set. Entries excluded when the checkpoint was saved are counted separately. If the restore succeeded but the host couldn’t save its link to the original checkpoint, keep using the new session. If the outcome is unknown, check the session before taking further action.

To start empty instead, choose **Save checkpoints** or **No checkpoints** and confirm the settings.

## Manage a chat’s tools

With the native Rust service, open **Chats and windows → Tool catalog** or choose **Context → Tools** beside the model. Expand a category to see its tools and availability. **Release details** shows the saved catalog and, when different, the current release. Finish any turn and empty the queue before changing tools. Pause an active goal first.

- **Reset tools** keeps the same catalog. It clears the selected category and revokes grants and saved tool references. When Mutation can write, active slots return to their original versions or empty slots. With Mutation off or frozen, activated tools stay in place. Drafts and version history survive. A host that supports reset while Python is idle keeps ordinary variables in the running process.
- **Update catalog** is offered for incompatible releases. It removes native category history, grants, activations, drafts, versions, trial and run records, and receipts for this chat, even with Mutation frozen. The native authoring preference is kept. For a legacy Python catalog the original stays intact and native authoring starts off.
- **Repair catalog** appears when the saved custom tools fail verification or the older Python catalog changed. Repair uses the current release, which may already be installed. It clears the selected category and grants, archives the existing custom tool records and turns off Mutation writes for this chat. Saved tool references stop working. If the reason changes during review, start a fresh review.
- **Close Python** appears first if the operation requires a stopped process. Closing Python can lose in-memory work and has its own confirmation. Review the refreshed catalog separately before changing it.

Each confirmation lasts 30 seconds. Escape or **Cancel** dismisses it. Switching chats, a changed revision or a disconnect invalidates it. Refresh after an uncertain result. The desktop never retries a change automatically.

## Browse in a Windows chat

In the connected main window, select the globe (**Browser**) beside the other workbench controls. Enter an HTTP or HTTPS address, then press Enter or **Go**. A bare host uses HTTPS. Use **+** to open a tab, select its title to switch, and use its **×** to close it. The toolbar provides Back, Forward and Reload or Stop. Closing the pane hides its tabs. It does not grant the agent access to them.

The pane needs the [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/). Tabs within a chat share one private session. Other chats have separate cookies and site storage. Closing the last tab, deleting the chat or disconnecting ends that session. Restarting does not reopen these pages. The pane is unavailable in trial profiles and detached chat windows.

When **Save download?** appears, check the filename and site. Choose **Save…** and a new file on a local drive, or **Cancel**. Progress and cancellation stay with the originating tab. Return to that tab to check the result. **Done** dismisses the notice. The pane accepts one active transfer per tab up to 256 MiB. It refuses existing destinations and files inside the app or its profile. Closing the tab cancels an unfinished transfer.

## Choose a browser on Windows or Linux

On Windows these settings control the agent's separate managed Chromium session. They do not expose pages in the visible Browser pane.

In the main window, open **Settings → Tools → Browser** to check the current chat’s access. This page appears when the native host confirms managed browser support. **Refresh** checks the installation and the chat’s saved choice without starting a browser. If the managed browser is missing, the page reports it as unavailable.

In an idle chat, choose **Use managed browser…** and review **Allow for this chat**. This saves a choice for the current chat only. The agent can visit sites in a separate browser without a visible window. The browser starts on the next browser request with video recording off. You’ll need to approve access again after a disconnect or restart. **Back** leaves the saved choice unchanged.

With approval active, choose **Review managed tabs…** when available. Pick **Preview…** beside a site to see the visible part of its tab. Check the site, chat and image for private information before choosing **Add to draft**. You can cancel or remove the attachment before sending. The model receives the image only when you send the message. A changed tab, chat or approval requires a new review.

To end access earlier, finish the current request and choose **Revoke access…** when available. **Close tabs and revoke** closes this chat’s managed tabs and may discard unsaved page data. The saved choice and other chats stay unchanged. Refresh to check access after an uncertain result.

With the managed browser installed, `--managed-browser` opens the review and chooses **Back** on Windows and Linux. It verifies that approval is still absent after relaunch. The check uses one disposable chat and starts no browser or Python worker.

## Choose a browser on macOS

In **Settings → Browser**, check which browser this chat uses and whether it inherits the default. **Refresh** checks the chat’s tab inventory without opening a tab. **List saved recordings** shows names and sizes of completed recordings owned by this chat.

If you start an HTTP or HTTPS download from the main page of a visible built-in tab, check the source and choose **Save…**. In the macOS dialog, choose a new filename in a local folder outside the app and its profile. Cancel to decline. The limit is 256 MiB. An existing file is never replaced. Stay on the same page while the download finishes. The file stays local and is not shared with the chat. Use the main tab for downloads.

To let the visible page open one child, select the two-window button **Allow one pop-up from this page for 15 seconds** and activate the link. Select it again to cancel. WebKit keeps automatic pop-ups disabled. The child opens inside the same tab with its chat’s private storage and can communicate with its opener. Only the main page can request it. Blank windows and HTTP or HTTPS navigation are supported. Further pop-ups, file transfers and media requests from the child are blocked. While it is open, browser commands and tab capture are unavailable for this chat. Close the pop-up or switch tabs to return. A new parent document, disconnect or hiding the pane closes it. The child is never saved as a tab. Some providers require an external browser.

If a saved external browser is unavailable, **Use built-in for this chat** changes only this chat. To change the inherited choice for all chats that follow the default, select **Set built-in as default**, review the change and choose **Change default**. This leaves explicit chat choices in place.

When the host has a verified managed browser, choose **Use managed browser…** and **Allow for this chat**. The agent can use a separate browser without a visible window. Video recording is off. The choice applies only to this chat. Approval expires when the host exits. A saved preference alone never starts the browser. With the optional Playwright runtime installed, `--managed-browser` checks approval, cancellation and the need to approve again on relaunch.

Tracing is off by default. If the host supports it, open **Use managed browser…** or **Review tracing…** in an idle chat. Check **Allow one trace on my next turn** and confirm. Replacing an active managed browser closes its tabs and stops its process for this chat. A new process starts only on a later browser request. This permission expires in two minutes and applies only to your next turn. The agent still has to start the trace. Use **Disarm** before recording or **Stop and discard** during recording.

**Review the ZIP separately.** Traces can contain passwords, cookies, typed input, screenshots, request data and page content across all managed tabs in this chat. Check the size and SHA-256 before choosing **Share ZIP with code and model**. Sharing saves the ZIP as a chat artifact that remains accessible after the turn. **Discard**, dismissal, expiry, disconnection and chat changes leave an unapproved archive unshared. The isolated `--managed-trace` check opens one synthetic page, verifies a second confirmation and discards the ZIP.

When an agent is waiting for an unavailable browser, a prompt appears above the composer. **Use built-in** saves the choice for this chat. For a managed browser request, **Managed…** opens the same review when supported. After the host confirms the change, choose **Retry** to continue the waiting action or **Cancel** to skip it. Cancelling after a save keeps the new browser choice. Switching chats or disconnecting ends the pending request. The desktop never retries an action on its own.

When paired with a host that supports page controls, the built-in browser can wait up to 20 seconds for a CSS selector in the current document. Back, Forward and Reload act on the requested tab and leave the visible tab selected. A select control accepts option values or labels from the observed page. A page observation returns up to 1,000 controls by default. Where available, it reports checked and selected states as booleans. Read the page again to refresh element references after navigation or a rejected action.

Selecting an agent page leaves the user's visible tab in place. WebKit supports Tab and Shift+Tab between adjacent controls, text selection in plain fields and Enter on a single-line field with a valid default submission. Page handlers run first. A click or keypress can report a new document only when WebKit confirms the navigation and that exact destination finishes loading next on the same tab. A redirect or an unrelated document change cannot confirm delivery. Check the page before repeating an uncertain input.

## Manage local models

To load a local model at startup, open **Settings → Models → Local models → Installed → Startup** in the main window on a regular native launch. Verify the llama.cpp executable, model and optional projector, then choose **Turn on prewarming**. This can increase startup time and memory use even if you use a cloud model. You can turn prewarming off if the files are missing. The preference takes effect on future regular launches. It leaves the current engine and your chat selections unchanged.

Open **Settings → Local models** to see installed GGUF files, available memory and the current engine state. **Refresh** checks the profile again. Select **Load…** to review the model file, its vision projector if present and any running model that will stop. **Eject…** stops the shared engine and keeps the files and selection. Each chat keeps its model choice. To change that choice, use the model picker in the chat.

The app checks the model file and running engine against the reviewed details. If either changes, refresh and review the new selection. Older hosts and externally managed engines allow browsing only.

In the main window, open **Settings → Models → Local models → Find models** to search Hugging Face. Review each search, file listing and download separately. Each request starts anonymous. Select the saved key only for the action that needs it. Choose a complete model and an optional vision projector, then check the repository, commit, file sizes and SHA-256 values where available. **Downloads → Refresh** shows progress. To stop a transfer, review **Cancel download…** and confirm the transfer ID. Downloading leaves the model unloaded.

Under **Installed**, **Remove…** is available only for eligible downloads that are no longer selected or running. Check the folder, commit, model parts, vision projector and download record. **Delete files** permanently removes the listed files. **Back** leaves them in place. Refresh before another change.

Choose **Engine…** to inspect llama.cpp. On supported platforms, select a compute backend and review the proposed install, update or repair. Confirming lets VARIANT-1 download the selected build from GitHub if needed, verify it and activate it for this profile. Any running local model will restart, which can interrupt other chats. **Back** dismisses the review without starting a job.

**Cancel installation** targets the job on screen. If you lose the connection, reopen **Engine…** and choose **Refresh** to check the outcome. The desktop never resubmits an installation or cancellation on reconnect.

## Check provider recovery

Open **Settings → Models → Provider recovery** in the main window to read this profile’s saved backup models and limits. Select **Refresh** to read them again. Additional routes for internal tasks and vision stay inactive in the native desktop.

In a regular native profile, choose **Edit** to change the order, limits or reasoning settings. To change a model’s reasoning, remove it and add it again from the current list. You can keep, move or remove saved entries that are no longer listed. Choose **Review changes** and check all four lists before **Save changes**. Saving affects every chat in the profile and turns off automatic recovery in Python until you approve it there again.

With suggestions on, quota and rate limits can put a provider on cooldown. One attempt leaves no backup suggestion. The saved wait limit never delays a native chat. **Refresh** discards a draft, as does leaving the editor or reaching the five-minute limit. If a save is unconfirmed, refresh before making another change.

After a failed chat request, **Backup models** shows the alternatives available at the time of failure, including in a detached chat. The desktop never switches models or resends the message automatically. To try another model, select it in the chat and compose a new message.

## Connect a chat to an existing server

In the main window, select an idle chat and open **Settings → Models → Existing server**. This reads the saved settings for MLX, vLLM, SGLang or an OpenAI-compatible server running on this computer. It requires a supported model, a literal `http://127.0.0.1:<port>` address and no API key. The app never starts or stops the server.

Choose **Review connection…** and verify that you trust the process listening at the displayed address. Check the exact model and context size. **Connect for this chat** requests the model list once and switches this chat to the reviewed model. Future prompts can include chat history and attachments. Other chats and the default model stay unchanged.

Select **Refresh server settings → Review disconnect… → Disconnect chat** to close the connection. The saved model stays selected but unavailable until you connect again or choose another model. Closing the server connection, switching chats, changing settings or restarting the app can require fresh approval. There is no automatic reconnect or fallback. Each review expires after 30 seconds.

## Run a saved recipe

In **Settings → Recipes**, choose **New recipe…**, give it a name and select an installed GGUF model. Review the file before saving. Saving, editing and removing a recipe leave the model files on disk. Private launch options stay hidden and survive edits.

**Launch…** uses the profile’s managed llama.cpp engine and its current settings. The engine ignores extra arguments and environment variables saved on the recipe. Stop a running recipe before launching another. If a model was loaded directly, eject it from **Local models** first. **Cancel launch…** targets the pending job. **Restart…** and **Stop…** target the running process you reviewed. Another chat using that process can be interrupted.

After repeated failures the host can pause launches for that recipe. Wait a few minutes, then choose **Refresh**. When the pause ends, choose **Launch…** or **Restart…** to try again. You can still stop a running recipe or edit or remove an inactive one.

Refresh after a lost connection or an unexpected change. The app checks status without repeating the action. Remote recipes, recipes with automatic startup enabled and recipes on older hosts are read-only.

If the previous app queued a remote recipe or a runtime this desktop cannot run, that job can block other launches. In the regular main window, choose **Review cancellation…** when available. Check the recipe, runtime and job ID, then choose **Cancel queued launch** or **Back**. Cancellation affects only this pending job. The previous app can queue another launch if automatic startup is enabled. Choose **Refresh** to check the latest status after a cancellation attempt.

## Choose credential access for this profile

Open **Settings → Accounts → Credential access** in the native main window. Compare the access in effect now with the saved choices. Select **Model providers**, **Connected services**, or both. Clear both to disable access. Select **Review changes** and check the proposed access before you save.

The host can create a key for a clean profile or use its existing key. It never imports or replaces a key through this control. Disabling access keeps the key and saved credentials. Current access lasts until you quit. Reopen VARIANT-1 to apply saved changes. Launch overrides make the controls read-only. If the host can’t verify credential storage, check that the original key and profile permissions are intact.

## Manage provider API keys

Open **Settings → Accounts → Provider API keys** and search for a built-in provider. If the control is disabled, check **Credential access** for model providers and reopen the app after saving. Only providers with a verified built-in address and editable key storage appear.

Select **Add API key…** and check the full destination. Chats using that provider can send requests and the saved key there, which may incur charges. Saving keeps your current model selection and makes no test request.

With one saved key, **Replace key…** changes that key and **Add another key…** keeps both. With multiple keys, use the displayed key ID to choose which one to remove. Removal applies to this profile. To revoke a key at the provider, use the provider’s own controls. If the confirmation is missing, refresh Accounts and check the current IDs before making any further change.

## Add a custom model endpoint

Open **Settings → Accounts → Custom endpoints** and choose **New endpoint**. Enter a name, the base URL of an OpenAI Chat Completions server and the exact primary model ID. Leave the context window blank to use the default. Use HTTPS or an HTTP loopback IP such as `http://127.0.0.1:8080/v1`. Omit a trailing slash, credentials, query and fragment.

Choose **Review endpoint…** and check the address before saving. This saves the destination without a key, leaves discovery off and keeps the current default. If the server requires a key, enable model credential access for this profile, then choose **Add key…** for that exact address. Only trust a local address if you control the service listening there. Requests using the saved key may incur charges.

An edit keeps the address, saved key, other model IDs and discovery setting. Add a separate endpoint to change the address. Endpoints in use by a chat, default or fallback cannot be edited or removed. Clear the key before removing an endpoint. Other protocols and multi-key configurations are read-only here. If a save is unconfirmed, check the refreshed list before trying again.

## Connect a subscription

Open **Settings → Accounts** in the native app. MiniMax Global, MiniMax China and OpenAI Codex have separate sign-ins. Each applies to chats using that provider in the current profile. The Codex device flow leaves your existing Codex CLI account alone. The host enables the controls when credential storage is available for the provider.

Choose **Connect…** and review the provider before selecting **Request code**. Open the displayed address yourself, check the one-time code and keep the panel open until sign-in finishes. Canceling, leaving Accounts or closing Settings dismisses the code and asks the host to cancel. After a lost connection, refresh the account status before trying again. **Disconnect…** requires separate confirmation and removes the saved sign-in for that provider from this profile.

### OpenCode Go Workspace

When the host supports workspace sign-in and model credential access is enabled, choose **OpenCode Go Workspace → Connect…**. Review the destination and choose **Request code**. Open the displayed OpenCode Console address yourself, verify the code and select the workspace you want to use. Signing in again replaces the workspace sign-in saved in this profile. CLI accounts and API keys stay separate.

You can select supported workspace models for an individual chat. A saved sign-in may have no eligible models. **Disconnect workspace** removes the local sign-in and asks OpenCode to revoke the token. If revocation is unconfirmed, check the workspace in OpenCode Console.

### Google AI on Unix source builds

**Google AI (Antigravity)** appears only when the source host has an explicitly configured OAuth client and allows sign-in for this profile. Bundled builds omit these controls. In **Settings → Accounts**, review the client ID and requested access. Free-tier enrollment is optional and starts unchecked each time. Only enable it if you want Google to enroll an eligible account. Closing the window can’t reverse an enrollment that Google has already accepted.

Choose **Get private sign-in link**, open it yourself on this computer and keep the app open to receive Google’s reply. The link expires within ten minutes. Keep it private. If sign-in is interrupted after requesting enrollment, check your account before trying again.

After sign-in, **Check Google AI…** lets you review a separate request for a model list. This may refresh the saved sign-in. Choose a supported model for a chat separately. **Disconnect Google AI** removes this profile’s local sign-in. Manage account permissions and enrollment at Google.

### Personal xAI sign-in

When running the desktop from source, **Settings → Accounts** also shows xAI if the host allows a personal subscription and this profile has credential storage. This sign-in is for personal use only. Packaged builds omit this control.

Review how this profile uses the subscription and any saved API key. Choose **Get my personal sign-in link** and open the entire private link yourself in a browser on the same computer. Keep the panel open while you finish. The link expires within five minutes. Closing the panel requests cancellation.

Disconnecting removes the subscription sign-in. When the current policy allows a saved API key to take over, **Disconnect and allow API key** confirms that future xAI requests may incur charges.

Google AI and OpenCode Go Workspace model choices apply to one chat. If the signed-in account changes while the picker is open, refresh the list and select the model again. Favorites retain the model name and provider only.

## Set up Azure AI Foundry

Open **Settings → Accounts → Azure AI Foundry → Set up Foundry…** and enter your HTTPS endpoint and deployment or model ID. Use a lowercase hostname. If the endpoint includes a path, keep its exact capitalization and omit the trailing slash. Choose **Review settings**, check both values, then select **Save settings**. This stores the destination in the current profile and leaves the default model unchanged.

If credential storage is available, select **Add API key…** and verify the full destination again before entering your key. **Save key** stores it for this profile. Chats using Foundry send their requests and the key to the saved address and may incur charges. Setup itself makes no Azure request.

**Replace API key…** and **Remove keys…** affect all saved Foundry keys in this profile. Both require a separate review. To change an existing endpoint, first switch any chats and defaults using Foundry and remove the saved Foundry keys. If a change can’t be confirmed, use **Refresh accounts** to check what was saved.

## Check Ollama Desktop Cloud

Open Ollama and sign in there. In **Settings → Accounts**, select **Check models** next to **Ollama Desktop Cloud** to request the available cloud models from Ollama on this computer. VARIANT-1 leaves that app and its credentials under your control. Opening Settings and refreshing account status are passive.

The model picker lists supported models after the check. A successful listing confirms that the app answered. Account access is checked when you use a model.

## Check Hermes Agent

Use **Settings → Accounts → Hermes Agent (Nous OAuth) → Check models** with a trusted Hermes proxy that is already running on this computer and signed in to Nous. VARIANT-1 checks the local proxy on port 8645. Your sign-in stays with Hermes.

The picker keeps the exact model ID, including any `:free` or `:paid` suffix. A Hermes selection stays on that provider. If the model is unavailable, check the proxy again or choose another model.

## Check LM Studio

In **Settings → Accounts → LM Studio**, verify that your LM Studio server owns `http://127.0.0.1:1234/v1`. The address alone cannot identify which app is listening. Opening Accounts leaves the server untouched.

Without a saved key, choose **Check models**. With a saved LM Studio key, choose **Review key use…**. Selecting **Use saved key** sends the key to that server to list models. Chats using these models also send the key and their requests to the same server. Cancel to leave the key unused. Each new check requires another review.

The picker shows exact model IDs, including quantization and instance suffixes. With a saved key, chats share the connection you approved. If LM Studio closes that connection, the host restarts or you change the credentials, refresh Accounts and review the key again. A closed connection can first become apparent when you send a message. Check the chat before resending.

## View peers for the current chat

In the main window, open **Settings → Tools → Peers** to read incoming messages, newest first. **Directory** searches chats and registered external peers. Choose **History** to read the messages between the current chat and that peer, oldest first. **Back** returns to the prior page. Updates are indicated until you refresh. Reading these pages sends no peer messages.

**Grok bridge** shows existing connections for this profile. The native bridge delivers messages to the inbox without waking an agent. If a connected peer still has an older agent prompt preference, choose **Review inbox only…** to check the peer, connection and revision. **Save inbox only** updates this peer across chats in the profile. Conflicting or unverified connections are read-only. Refresh after a timeout or an unconfirmed change. Nothing is installed, launched or retried automatically.

On a regular native source launch, **Review setup…** appears only when the host has enabled setup and published the bridge. Verify the Grok executable and its SHA-256, adapter directory, bridge executable, discovery directory and profile. **Install adapter**, **Repair adapter** or **Switch profile** authorizes Grok to trust and enable the adapter for future connections to that profile. Switching directs future connections from the listed previous profile to the selected one. Setup won’t start a chat or send a message. Cancel to leave the installation unchanged. The review expires after one minute or when you leave the chat. If setup is unconfirmed, inspect Grok’s installed plugins before trying again. Packaged and trial launches keep setup unavailable.

When the source host also allows reading saved sessions, choose **Saved sessions…** in **Grok bridge**. Check the profile, Grok executable, SHA-256, Grok home and working directory. **List sessions** starts a temporary helper that may access the selected Grok account. It reads up to 100 session IDs, titles, working directories and update times. It won’t open conversations or send prompts. Each page needs a separate approval within one minute. Choose **Review next page…** to continue or **Back to bridge** to close the list. Cancelling the review, changing chats or losing the connection clears the review. The app never retries a session request automatically.

If the host supports launch, use **New session…** or **Resume…** beside a saved session in this chat’s working directory. Launch requires the verified adapter for this profile. Check the executable, profile and directories, and for Resume verify the session title and ID. **Start in Terminal** or **Resume in Terminal** authorizes that launch once, within one minute. Grok may use the selected account and access local files. VARIANT-1 won’t submit a prompt or grant permissions. Open **Terminal**, choose **Refresh** and hover over a tab to match the terminal ID to the launch receipt. If launch is unconfirmed, check for a running session there before trying again.

On supported Unix source builds, **Connect…** beside a live Grok session lets you review access for the current chat. Verify the session ID, connection number, leader PID, profile, executable, SHA-256 and directories. **Connect this chat** gives the chat’s runtime access to that session. It sends no prompt, grants no permissions and leaves inbox delivery unchanged. Choose **Refresh** to check the result. To end access, choose **Disconnect…** and confirm **Disconnect this chat**. Disconnect before connecting to another session. Changing chats, transferring the chat or losing the connection also ends access. After an uncertain result, refresh before taking any further action.

To check for a tool request, choose **Refresh** in **Grok bridge**. If **Review permission…** appears beside the connected session, check the profile, session and full tool request. Choose **Reject once** or **Allow once** where offered, then confirm the selected response before the timer expires. Allowing a request lets Grok run that tool once with its existing access. **Cancel** leaves the request unanswered. A delivery receipt confirms only that the controller received your decision. Check the Grok session for the tool outcome. The app never resends a decision or grants ongoing access.

## Manage service keys

Open **Settings → Tools → Service keys** in the main window to review the current profile. If access is off, enable **Connected services** under **Models → Accounts → Credential access** and restart the app. Only editable services appear. Pick **Add**, **Replace** or **Clear**, verify the service and destination, then confirm. Clearing a key here leaves it valid at the provider. Select **Refresh** to review another change.

Changing the selected web provider’s key cancels ongoing searches. A provider you chose anonymously stays anonymous until you disable and reselect it. An older provider selection may use the key on the next search. **Find models** asks separately about key use for each operation. Browser keys are separate from search keys, even at the same address. Saving a key does not open a browser or test a connection.

## Choose a web search provider

In the main window, open **Settings → Tools → Web search**. Choose **Review…** to check where searches will go, whether they use a saved key and whether managed SearXNG can start on a regular launch. Confirm **Use provider** or choose **Disable…** and confirm **Disable web search**. Either change applies to all chats and cancels searches in progress. Opening or refreshing this panel makes no search requests. Refresh after two minutes or if another window changes the settings.

On a regular native profile, choose **SearXNG status** to read the last known state. **Refresh cached status** leaves the server untouched. Review each local action separately. **Check service** reads `/config` and may inspect a saved container. **Start service** can write private settings, start the app’s container or run the displayed local image, then read `/config`. It never pulls an image. Searches can contact external providers. **Stop service** is limited to a verified app container and can interrupt searches in other chats. These actions leave the provider and startup preferences unchanged.

## Review messaging access

In the main window, open **Settings → Tools → Messaging** to read the profile’s gateway status. **Pending** lists requests, **Paired** lists approved users, and **Policy** summarizes each platform’s allow rules and conversation limits. Opening this page starts no adapters and sends no messages.

Choose **Setup** to edit sender rules or manage the bot token for an inactive Telegram or Discord adapter. Token changes require **Connected services** access. Review the service addresses before saving. Clearing a token removes the local copy. It does not revoke the token at the service. Previous conversations or pairings can prevent adding a replacement. Saving leaves the adapter disabled. Refresh and review activation separately in **Policy**.

Choose **Approve…** or **Deny…** for a pending request, or **Revoke…** for a pairing. Check the exact platform, user ID and conversation before confirming. The change applies to future messages across the profile. Denying a request does not block the user. Revoking a pairing leaves other allow rules in effect. Previously rejected messages are never replayed.

In **Policy**, review a gateway, adapter or **Allow all users** change before choosing **Save policy**. Saving starts no connection. Disabling can stop a live link. Enabled settings can take effect on a later messaging-enabled launch or when you return to the Python app. Check the listed rooms, users, pairings and prefix. Paired users bypass the user list. If rooms are listed and the user list is empty, anyone in those rooms can pass the user check even with **Allow all** off. Room limits, prefixes and Discord server mention or reply rules still apply.

Choose **Refresh** before another settings change or if a settings change is unconfirmed. Each review lasts up to two minutes. Refreshing or changing the configuration from another window ends the review. Hosts without these checks are read-only.

On a regular native launch with connection controls, choose **Read Telegram…** or **Read Discord…**. This reads local information only. A new account may ask for the bot’s public numeric ID. Enter that ID and choose **Read connection…**. Review the identity, destinations, access rules and queued work before choosing **Connect for this launch**. The app uses the saved token to check the bot ID first. A verified connection can receive attachments, run paid model requests, send replies and reconnect automatically for this profile. **Back** discards the review.

Choose the same **Read** action again to check the connection or review **Stop connection**. Starting does not confirm that the bot is connected. After an uncertain result, read the connection again before deciding what to do. Account, policy or pairing changes can end a link. Stop an ended connection before reviewing a new one. Stopping keeps the saved settings and delivery history and cannot undo work already in flight.

## Review installed plugins

Open **Settings → Tools → Plugins** in the main window of a regular native profile. Select **Review enable…** or **Review switch…** to compare the latest installed version and SHA-256 digest with the active version. Plugins can run local code when used. Approve only versions you trust. Existing chat pins stay in place when enabling or switching.

**Review disable…** shows the active version and how many chat pins will be cleared across the profile. Installed files and developer mounts stay in place. Choose **Back** to decline a change or **Refresh** to read the current list again. Each review expires after two minutes.

To inspect local packages, choose **Inspect folder**. Only direct folders in `config/plugins` are considered. Unsupported and ambiguous packages are skipped. Select **Review install…** and check the folder, version, digest and file totals. **Install disabled** copies one package without enabling it, launching its code or installing dependencies. Any active version stays in place. Select **Refresh** for a separate review before enabling or switching.

**Review queued requests…** checks eligible plugin requests from the previous app for the current chat. It shows up to 32 requests that have never started. Other jobs may still be queued. To cancel one, select **Review cancellation…** and check the action, package, version and job ID. The digest identifies the queued work record. Choose **Cancel queued request** or **Back**. Installed versions, activation settings and developer mounts stay unchanged. Check the queue again manually after a cancellation or lost connection. Each new review replaces the previous review.

## Connect an MCP server

In the native host, open **Settings → Tools → MCP** from the chat that will use the server. Select **Refresh servers** to see the profile’s configured servers and their status for that chat. In a trial profile, this list is read-only. Use a regular profile to connect, change or remove servers and call their tools.

1. Give the server a unique ID. Choose **Local** for an executable and enter its absolute path with one argument per line. **HTTP** and **SSE** use an HTTPS URL. A loopback IP address can use HTTP.
2. Use **Add credential** to name each environment variable or HTTP header. Choose a header prefix if needed. Keep secrets out of the ID, URL and arguments. Those details are part of the saved configuration.
3. Select **Review connection** and verify the server, destination and arguments. Local programs run with your account permissions. Enter values only in the masked fields, then choose **Connect**. This saves or replaces the server configuration in the profile. Only the reviewed connection in this chat receives the values. Reconnecting requires another review and fresh values.
4. To stop a connection, select its server and confirm **Disconnect…**. **Remove…** deletes the registration across the profile. If a confirmation is lost, refresh before making another change. The app won’t replay it.

The `--mcp-grant` smoke test uses a loopback server and a generated value. It checks cancellation, connection, disconnect, removal and relaunch, and scans the disposable profile for the test inputs.

## Voice settings

With native Rust services, open **Settings → Tools → Voice** to choose available providers for spoken replies and transcription. You can pick a voice when the provider lists voices. Adjust speed from 0.25× to 4× and choose **Review speed…** to see the proposed change. Check the destination and choose **Save voice setting**. Each change applies to all chats in this profile. An expired review requires a refresh. A lost confirmation never resubmits the change.

Open **Speech keys** to add, replace or clear a dedicated key for transcription or spoken replies. If access is off, enable **Accounts → Credential access → Connected services** and restart. Check the service and exact address before confirming. Saving makes no test call and keeps the selected provider. Clearing a key may restore use of a shared model account. If **Read replies aloud** is on, subsequent replies can use the new key automatically.

**Read replies aloud** starts off. Enabling it sends completed replies to the selected speech provider, which may process them remotely and charge for use. Turning it off remains available even when that provider is unavailable. Selecting a transcription provider does not capture or send audio.

In a regular macOS profile, choose **Review voice sample…** in the main window when the selected voice supports it. Check the destination, voice, speed and key use. **Play sample** requests “Hello from VARIANT-1.” once. A keyed service receives its dedicated speech key and may charge for the request. The sample uses no chat text, reference audio or shared model key. **Back** declines. **Cancel sample** prevents playback but cannot recall a submitted request. **Stop playback** stops the sound on this Mac. Use **Refresh** for another review.

### Dictate a draft on macOS

In the packaged native app, choose **Dictate a message** beside Send. Check which transcription provider will receive the audio, then choose **Record**. If macOS asks for access, grant it and choose **Record** again. Choose **Stop recording** when you finish. Recording stops after two minutes. Leaving the window during recording discards the clip.

**Transcribe** sends this recording to the displayed provider. A cloud provider may retain the audio or charge for processing. You can cancel before this step to discard the recording. Once processing starts, cancelling may leave the provider working on audio it has already received.

Review the transcript and choose **Add to draft** to append it to the current chat. You can edit it before choosing **Send**. Switching chats or disconnecting discards the pending dictation.

### Listen to replies on macOS

In the main window of a regular native profile, choose **Play reply…** under a saved assistant message. If the reply just finished, reopen the chat to load the saved copy. You can choose a message from an earlier history page too. The control requires a complete saved reply of up to 12,000 characters and an idle chat.

Check the text, voice, speed and destination. The review shows the original text, including Markdown, with outer whitespace removed. **Approve and play** requests audio once. It leaves **Read replies aloud** unchanged. A speech service can receive and retain the text and charge for processing. Even a service running on this computer can forward requests. A keyed service must use a dedicated speech credential.

Choose **Cancel** before approval to send no text to the speech service. **Stop** prevents further playback on this Mac. It cannot recall text already sent. If audio is too large to play, try a shorter reply. If playback is unconfirmed or the chat changes, open a new review before trying again.

With **Read replies aloud** enabled, automatic playback starts only after a message you submitted in this window finishes successfully in the current chat. Use **Skip speech** while waiting or **Stop speech** during playback. Starting a new turn, switching or deleting the chat, disabling speech or losing the connection discards the pending audio and stops playback. Returning to the chat won’t replay it.

## Review a desktop action

The native Rust service asks the main window for permission before each desktop operation. Even listing windows can share app and window titles. Check the chat name, the action, the target window, any text or keys and whether the agent will receive window text or a screenshot. The review shows typed values as quoted plain text. Decline requests that involve sensitive information.

Scroll to the end of a long review to enable **Allow once**. The decision applies only to that operation. **Decline**, Escape or clicking outside the review cancels it. The request expires when the timer runs out, the run ends, the chat changes or the connection closes. If confirmation is lost, check the target app before asking again. The desktop never retries an approval. System permissions are managed separately under **Settings → Desktop control**.

## Review proposed file changes

With the native Rust service, an `apply_patch` proposal opens in the main window for the active chat and turn. Check the project folder, kernel generation and project revision. Use **Next file** and **Previous** to inspect every affected path and its changes. The preview uses plain text and marks CRLF line endings. **Apply once** becomes available after you reach the end of each file. The host checks the project and file versions again before writing. The tool result reports whether the write succeeded.

**Decline** or Escape refuses the proposal. The review also expires if the timer runs out, the chat or run changes, or the connection closes. The desktop never resends approval after a lost reply. Check the files before trying again if confirmation was lost.

## Run the local fixture

Start from the checkout root with the [development setup](SETUP.md), including the project Python environment, Node, a graphical desktop and a recent stable Rust toolchain with Rust 2024 support. The [validation guide](VALIDATION.md#rust-kernel-supervisor) describes how to use the repo-local toolchain. These examples assume Cargo's default target directories and a macOS shell.

```sh
cargo build --locked --release -p variant1-host --bin variant1-host
cargo build --locked --manifest-path rust/desktop/Cargo.toml --features smoke
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --capabilities --browser --relaunch
```

The harness opens a real window. Give it control until the window closes. It supplies a temporary home and a fresh application profile. Most scenarios also use an HTTP model fixture on loopback to check two independent chats, their transcripts and the host process tree. The setup scenario runs without a model provider. The smoke input driver is compiled only with the `smoke` feature and activated only for a marked test profile. The test harness uses Node and the project Python environment to exercise and inspect the app.

| Option | Coverage |
| --- | --- |
| `--tools` | Three scripted `ipython` calls in chat order A, B, A. Check unique execution IDs, persistent state, independent worker PIDs and ownership under the Rust host. Requires native host mode. |
| `--capabilities` | Includes the tool checks. Chat A reads a Unicode file in two ranges across turns. B awaits a command using `/usr/bin/printf`. The test compares hashes, worker generations and inventory IDs. |
| `--tool-catalog` | Run the native capability scenario with a disposable profile. Cancel the first review, then reset during idle Python if the host supports it. Verify continuity in chat A, then simulate an incompatible catalog for A while the app is stopped. Relaunch, update and reset A, checking both saved revisions and the untouched history of B. Includes `--relaunch`. Run separately from the model picker scenario. |
| `--catalog` | Load 403 model entries across two loopback providers. Use keyboard navigation, provider and text filters, favorites and recent choices. Change the default after sending a message, then check the original chat, the new chat and persisted choices after relaunch. |
| `--manage` | Rename, pin, archive, restore and assign a temporary project folder to the second chat while the first stays selected. Find a message by its text, clear search and verify the folder, name and pin after relaunch. Run separately from the tool scenarios. |
| `--browser-selection` | With native services on macOS, start with a saved external default in a private profile. Check the settings and cancel a proposed default change. Switch only chat A to the built-in browser, retry its waiting command, cancel chat B’s command and check both choices after relaunch. Run separately. |
| `--dictation` | Cancel a synthetic recording, review a second one and add the intercepted transcript to a draft. The test uses no microphone or transcription service. |
| `--voice-settings` | Cancel a speed review, save a new speed and verify it after relaunch. Open speech keys and cancel an empty-key review on source or verify disabled access when bundled. The local test service must receive no traffic. |
| `--spoken-replies` | On macOS with native services, enable speech for two chats, stop one reply, switch away from the other and disable speech. Relaunch to check the preference and confirm no replay. The loopback fixture returns silent WAV data. Test builds use an in-memory player without speaker access. Run separately. |
| `--runtime` | In chat A, verify input drops from 62,368 to 4,354 tokens on a 1,048,576-token window. Enable Mutation after the turn. Check that chat B is still off and uses a separate 32,768-token window. With `--relaunch`, confirm the saved setting in A and switch it off. Uses a disposable profile with no tool authoring requests. Run separately from tool, browser, catalog, chat management and automation scenarios. |
| `--turns` | With the native Rust service, pause a turn, remove one queued instruction and send a follow-up followed by a higher-priority steer. Verify their delivery order, stop a second turn and continue its held message exactly once. Run a goal to its budget, relaunch and clear the goal while preserving its transcript. Run separately from other chat scenarios. |
| `--messaging` | Check a disabled gateway with sample users, review each pairing action without saving, and verify unchanged settings after relaunch. |
| `--peers` | Read the current inbox, open another fixture chat’s history from Directory, return to the list, check an inactive bridge and reopen the inbox after relaunch. No preference writes or outgoing messages. |
| `--checkpoint-restore` | Save a Python checkpoint in a disposable chat, update its tool catalog and verify that the next command is blocked. Cancel one review, restore once from a fresh review, review closing the new worker, choose Back and verify that its process ID is unchanged before reopening the chat. The loopback provider and a local marker detect repeated calls. |
| `--continuity` | Cancel a change, save a checkpoint preference in one chat and verify the other still follows defaults. Insert a synthetic unsigned preference while the host is stopped, relaunch and check both cancellation and explicit reset. |
| `--terminal` | On macOS or Linux, open two chats in one disposable project. Exercise a PTY, a pipe fallback, Unicode input, process logs, cancellation and closing. Confirm the remaining test process exits with the host and only its output returns on relaunch. |
| `--summaries` | Stream two synthetic provider summaries over loopback. Wait for each live update in its own chat, open the completed summary, then verify one copy after relaunch. |
| `--existing-server` | Review a loopback fixture, cancel once, connect and disconnect, then relaunch. Check for exactly one anonymous model-list request and unchanged settings. |
| `--local-models` | Use `rustc` on PATH or set `RUSTC` to compile the loopback simulator. Cancel a load, reject a file changed during review, load the reviewed replacement and eject it. Review startup, go back and verify the preference stayed off. Check process cleanup and a passive relaunch. |
| `--engine` | On supported platforms, inspect the pinned build, open and dismiss the review and check the configuration again after relaunch. The smoke driver blocks installation and cancellation requests. |
| `--recipes` | With the same loopback simulator, edit a recipe, cancel a review, launch, restart, reject an old stop request, stop, create a second recipe, cancel its pending launch and remove it. Check private options, cleanup and relaunch. |
| `--hermes` | Exercise the same desktop provider controls with synthetic Hermes replies. The test leaves the installed helper and accounts untouched. |
| `--lmstudio` | Intercept both keyless and approved checks. Verify cancellation, the saved key review and a passive relaunch with synthetic metadata. |
| `--provider-keys` | Review, cancel, save, replace, add and remove synthetic keys. Source builds read the local host’s disposable inventory. Packaged tests use a simulated inventory. The harness intercepts every key change and verifies the provider settings file is unchanged. |
| `--foundry` | Review an example endpoint and model, cancel a key entry, then exercise saving and removing a synthetic key. The harness intercepts all changes and verifies the profile on relaunch. |
| `--ollama` | Read the desktop provider settings, intercept both explicit checks, and verify the model picker refresh and passive relaunch. No Ollama process or account is used. |
| `--reply-confirmation` | Interrupt the completion status update after the answer and usage are saved. Defer the review, then refresh the status and verify a single charge and answer. |
| `--reply-recovery` | Interrupt the transcript write in one chat and final settlement in another. Relaunch, defer both offers and confirm each fresh review. Verify one copy of each answer and one usage record per original turn with no extra provider request. |
| `--direct-commands` | Send the status usage request and the retired memory command. Confirm that arguments stay out of the transcript after relaunch and neither command reaches the loopback provider. |
| `--managed-image` | With the optional Playwright runtime staged, preview only a local Chromium test page. Verify the image, cancel once, add it to the owning draft and remove it. Check that the page loaded once. |
| `--tab-image` | Capture a local WebKit page, cancel, invalidate the review by switching tabs, add to the draft and remove the image after checking chat isolation. No image is sent. |
| `--attachments` | Drop text and a PNG, remove one file, send a separate file without a prompt and check chat isolation and restored labels. The fixtures run against a local synthetic provider without file picker or clipboard access. |
| `--google-account` | On Unix source builds, read passive Google client metadata, verify separate enrollment choices, cancel a private link and review model listing and local disconnect. All account actions use synthetic replies. No links are opened. |
| `--workspace-account` | Check the workspace sign-in review, device code, cancellation, disconnect and unconfirmed revocation. Source builds read passive metadata from a disposable host. Account actions are intercepted and the test never opens a sign-in address. |
| `--custom-endpoints` | Read the local host’s reserved test endpoint, then intercept creation, editing, key changes and removal. Verify that provider settings stay unchanged across relaunch. |
| `--credential-access` | Read a fresh disposable profile, cancel a review, then exercise creation, reuse and disabling through intercepted messages. Verify that no key or access setting was written after relaunch. |
| `--accounts` | Read account status from a disposable native host. Exercise MiniMax, Codex and, in source builds, personal xAI review with a temporary credential store. The test intercepts account changes before socket dispatch, supplies synthetic replies and never opens a sign-in link. |
| `--history-pages` | Open a disposable 1,201-message chat, view and close an indexed match beyond 6,000 characters, continue to the first page and return to the latest page. Verify detached paging and that the draft survives docking without a model request. |
| `--plugin-review` | Open an inert installed plugin and inspect a local fixture folder. Decline both reviews and compare package records after each exit. |
| `--external-context` | Review and cancel a capture, then save one view of two synthetic messages. Read, search and expand an entry, reopen the same view after restart and verify the stored transcript. |
| `--get-started` | Open the guide from an empty chat, review model setup options and explicitly run both Diagnostics reports. Relaunch and verify one empty chat, unchanged model settings and no credential creation or worker launch. |
| `--trial-profile` | Use a temporary profile and check the trial banner, paused schedules and Diagnostics. Verify that rejected paths leave the test directories unchanged. Set `VARIANT1_RUST_HOST_MODE=native-trial` for a source run. With `--bundled`, the harness passes the trial path to the executable. |
| `--chat-actions` | Open Agents, Message queue and Context usage. Verify that the draft and chat layout survive, then switch conversations. |
| `--chat-windows` | Send from a detached chat, focus it again, return a draft with an unsent attachment from one of two open windows and interrupt a window connection. Verify two turns across relaunch. |
| `--docking` | On macOS, arrange a chat, Files, Changes, Terminal and a loopback WebKit page together. Compare each drop with the preview, verify the native view bounds, cancel a move with Escape and verify per-chat browser isolation through relaunch. |
| `--changes` | Review both sides of a staged file, a Unicode path and an untracked file in a disposable project. Check chat isolation, reload, relaunch and unchanged file contents and metadata, including the Git index. |
| `--compare-profiles` | Create two stopped profiles with a single extra turn in the trial. Click **Compare**, check both warnings and all four history counts, then verify both folders stayed unchanged. Run separately with optional `--bundled` and `--captures`. No chat service or provider starts. |
| `--compare-profiles --verify-artifacts` | In the smoke driver, select **Verify saved file contents** and click **Compare**. Check a 13-byte file in both stopped profiles, an empty file added to the trial, the access grants and one automation result awaiting continuation. Capture the form, report, file counts and jobs. Neither profile changes and no automation runs. |
| `--files` | Open a file with a Unicode name in two chats sharing a disposable project. Check saving, line endings, conflict and quit prompts, then verify the saved contents on relaunch. On Windows, also check that the updated folder entry matches the saved file. |
| `--patch-review` | In a disposable project, approve a replacement, a Unicode filename and an empty file deletion together. Dismiss a proposal in another chat with Escape and decline a third. Verify file contents, worker isolation and that a private marker in the diff stays out of model requests. `review.png` contains only the synthetic preview. Requires the native Rust service. |
| `--worker-review` | Use a disposable paused task across four launches. Change its Python assignment while stopped, cancel one review, confirm a fresh review and verify the saved task stays paused. Only the explicit manual run may reach the loopback provider. Requires the checkout’s Python test environment. |
| `--automations` | Create and rename a paused automation, then check its empty history. With `--relaunch`, open it from the other chat, confirm one manual run against the loopback fixture, verify the saved model and result, and delete the test automation. Run separately from `--manage` and the tool scenarios. |
| `--desktop-review` | With the driver disabled, decline three synthetic window searches across two chats using the Decline button and Escape. Check that the private reviews stay out of model requests, then relaunch. Run separately with the native Rust service. |
| `--desktop-status` | With the native Rust host, open Desktop control in Settings, check the disabled driver state, refresh, close and continue with both chats. The harness disables the driver and never requests system permissions. |
| `--questions` | In chat A, answer a single-choice question, advance to a multiple-choice question and submit both answers. Skip the form in chat B, then check the original response in A. Works with the Python service and the native Rust service. |
| `--browser` | macOS only. Two tabs share one chat's test cookie. A third tab belongs to the other chat and has no cookie. The test switches chats and hides and reopens the panel. |
| `--agent-browser` | macOS only. Two CPython workers drive WebKit through the host. Check each page's owner, temporary storage, Unicode text, visibility, inventory and retention. Read a hidden tab, open another one, mark it for handoff, close a temporary tab and show the retained one. Works with the Python service and the native Rust service. |
| `--browser-input` | With the native Rust service, drive real WebKit controls on local test pages in two chats. Replace plain and rich text, clear an editor, send a key chord and click a control once. Check rejection after element replacement, a page undoing an edit, invalid input, fresh observations and interaction with a hidden tab. Can be combined with `--screenshots`. |
| `--page-actions` | Includes `--browser-input`. Test CSS waits, option selection by Unicode label and value, invalid options without input, and same-document and cross-document history in a hidden tab. Verify that a reload keeps the current tab selected. |
| `--browser-states` | Inspect 307 controls in WebKit. Verify checkbox, radio and tab state, disabled controls, password redaction, unique references, a changed selection and limits of three and zero. |
| `--browser-navigation` | Includes `--page-actions`. Follow a link and test keyboard navigation on a background tab. Check focus order, Unicode selection, a handled submit, a disabled submit and one GET and POST each. Verify stale references fail and the visible tab stays in place. |
| `--browser-history` | Includes `--browser-input` with the native Rust service. Request images with navigation, observation, edits and a hidden-tab click. The loopback model checks the color after each effect. Reuse a request key, reject a changed payload and verify one operation per effect in the owning chat without typed values or keys in history. |
| `--screenshots` | Includes `--agent-browser` with the native Rust service. The loopback model checks that each explicit capture produces one PNG of the requested test page. The last capture targets a hidden tab while a different tab stays selected. |
| `--abrupt` | Terminate the test UI abruptly and verify that its owned host, adapter if present, tested workers and port record disappear. |
| `--relaunch` | Start a second UI with the same disposable profile. Verify transcript and route restoration without new model turns. Combined with the relevant options, also verify the three tool rows, selected browser tabs and fresh website data. |
| `--captures DIRECTORY` | Write welcome, model picker and conversation images from the native renderer. The question scenario adds a form image. The turn scenario adds the queue and saved goal. The runtime scenario adds the input breakdown in Context usage. The chat actions scenario adds Agents and the empty queue. Chat management adds dialog and search images. The catalog scenario adds favorites and new-chat selection images. WebKit draws separately, so its page content is absent from renderer captures. The browser tests check the live web views and local server visits. |
| `VARIANT1_NATIVE_BINARY` | Use an absolute path to a smoke-enabled desktop binary when using a different Cargo target directory or release build. |

To test the interactive paths with the native service, run each scenario separately. Add `--abrupt` to force an exit before the relaunch.

```sh
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --questions --browser --relaunch
node scripts/test-rust-desktop.js --tab-image --relaunch
# Requires the optional Playwright runtime
node scripts/test-rust-desktop.js --managed-image --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --agent-browser --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --browser-history --relaunch
node scripts/test-rust-desktop.js --browser-navigation --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --manage --catalog --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --desktop-status --automations --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --browser-selection

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --voice-settings
node scripts/test-rust-desktop.js --dictation --relaunch
node scripts/test-rust-desktop.js --spoken-replies

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --runtime --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --turns --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --files --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
node scripts/test-rust-desktop.js --compare-profiles

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
node scripts/test-rust-desktop.js --compare-profiles --verify-artifacts

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --continuity --relaunch
node scripts/test-rust-desktop.js --peers --relaunch
node scripts/test-rust-desktop.js --messaging --relaunch
node scripts/test-rust-desktop.js --existing-server --relaunch
node scripts/test-rust-desktop.js --checkpoint-restore --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --patch-review --relaunch

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --desktop-review

VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
node scripts/test-rust-desktop.js --tool-catalog
```

For comparison, exercise the Python host and the Rust host with its private Python adapter. Both commands run the same desktop. Start with both host selectors unset.

On Windows, a source launch can show two Python processes when the virtual environment starts a separate interpreter. The desktop checks that the server belongs to the launcher in this checkout. If that check fails, close the previous instance before trying again.

```sh
node scripts/test-rust-desktop.js --relaunch
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
node scripts/test-rust-desktop.js --relaunch
```

## Manual use

For a separate manual profile, leave the smoke feature off. Set `VARIANT1_NATIVE_DATA_DIR` to a dedicated absolute path. The macOS default is `~/Library/Application Support/VARIANT-1 Native`. The profile includes local conversation data and browser addresses. Keep each experimental host mode in its own profile. Use the local fixture above for a fully configured model without credentials.

```sh
VARIANT1_NATIVE_DATA_DIR="$HOME/.variant1-native-manual" \
VARIANT1_RUST_HOST="$PWD/target/release/variant1-host" \
VARIANT1_RUST_HOST_MODE=native \
cargo run --locked --manifest-path rust/desktop/Cargo.toml
```

The Rust host in native mode runs its own API and store. Python cells still execute in per-chat CPython workers. Omitting `VARIANT1_RUST_HOST_MODE` selects the Rust host with its private Python service adapter. Omitting both host variables selects the existing Python server. Settings shows which combination was launched. The app locks its profile, verifies its own port record and checks loopback health before connecting. If the directory already contains a backend record it refuses to adopt it. Use a fresh directory for a separate instance.

- Use **Cmd+N** for a new chat, **Cmd+K** to search, **Cmd+B** to toggle the list and **Cmd+,** for settings.
- **Settings → Desktop control** reads the driver’s installation status. On macOS the permission indicators show the last check for this installation. **Unknown** means the app has no result yet. Only **Request permissions… → Continue** asks macOS about Accessibility and Screen Recording. Refresh and reconnect read status only. Set `VARIANT1_CUA_DRIVER=disabled` to keep the driver off for the entire launch, including in a staged build.
- **Automations** lists schedules across chats in this profile. A new schedule starts paused unless you enable it. It keeps the current chat's model. Choose daily, weekdays, a day of the week, an interval of at least 60 seconds or a cron expression. Times are local. Existing webhook triggers are read-only.
- Use **All**, **Enabled**, **Scheduled** or **Events** to filter the list. The local time preview helps check daily, weekday and weekly schedules when the next time is unambiguous. Previewing a time leaves the schedule unchanged. The seven-day success rate covers only the history rows loaded in the list.
- Before editing, running, pausing, resuming or deleting an existing task, the native app checks that the saved task still matches the one you reviewed. If another window changed it, cancel the review, select **Refresh** and read the updated instructions and schedule. A task the host cannot verify stays read-only.
- If Python changed a paused task’s tool category, choose **Review category** in **Automations**. Compare the last accepted assignment with the current Python setting and the proposed result. A task with a Rust assignment keeps its Rust category and revokes prior tool grants. Otherwise it uses the saved Python category. **Confirm category** leaves the task paused and preserves the Python settings. The review expires after 30 seconds. If the task changes or the connection drops, review it again.
- Confirm **Run now** to run once, even while paused. The host can use tools with your account permissions. An accepted run can still fail. Open **Run history** and choose **Refresh** for the latest results. Pausing or deleting a schedule also requests cancellation of pending work.
- If the app cannot confirm **Run now**, select **Check run** under **Schedules**. This looks up the original receipt without starting another job. A missing receipt or an unknown outcome can mean work already happened. Review **Run history** before running again. Dismissing the notice or disconnecting forgets the lookup without cancelling the job.
- Search matches chat titles, project names and saved message text. Press Escape to clear the query. Pinned chats appear first. Expand **Archived** to see archived chats.
- Choose **…** or right-click a chat to rename, pin, archive or restore it. You can manage a different chat without switching away from the one you’re reading.
- To delete the current chat, open **Manage chat → Review deletion…** in a regular native main window. Check the title, whether the choice covers a conversation or a branch, and the number of affected chats. Resolve drafts, open chat windows and pending work first. **Back** keeps the chats. Confirming hides those chats, closes their live tabs and retires related activity. Project files and saved browser history remain on disk. If the result or the next chat is uncertain, choose **Refresh chats** before taking further action.
- Use **Choose project folder** for the current chat or open another chat’s **Manage chat** dialog. Enter an absolute folder path or choose **Browse…** on macOS. Review the path, then select **Apply folder**. Changing or removing a project folder can restart that chat’s Python session and clear variables in memory.
- Open the model picker above the composer. Search by model or provider, then use the arrow keys and Enter or click a row. Select the star to save a favorite. The desktop keeps favorites and the last ten confirmed model choices in this profile.
- With the native host, switching to a model with less room can take a few minutes. If needed, the current model makes one attempt to summarize older replies. That request can use provider tokens. The full transcript stays in the chat. If the conversation still won’t fit, the current model stays selected. The desktop never retries a switch automatically.
- Use the reasoning control beside a model to choose an effort level or turn reasoning on or off if the provider supports it. **Managed** and **Always on** indicate models without an adjustable control.
- Select **Change** next to **New chats** or **Automatic** to set the default for future chats. Existing chats keep their model. A local default requires a loaded local model.
- Enter sends a message. Shift+Enter inserts a newline. The stop control targets the active chat's run.
- Select **Context** or its percentage beside the model to see the latest request’s input. The percentage uses the model's known context limit. Different requests can include different tool results, so usage may fall even when all messages remain. Context usage lists cached tokens and a separate estimate for the next request when available.
- Use **Mutation** in the footer to let the agent create and update tools for the current chat. The host must allow authoring and confirm that the chat is idle. Turning it off keeps activated tools available. If a change is unconfirmed, choose **Chats and windows → Refresh chat** and check the setting in the footer.
- When an agent needs an answer, the chat shows a question above its composer. Choose an option, type a custom answer, or skip. A question mark identifies other chats waiting for input. The desktop checks outstanding questions on reconnect and never resends an answer automatically.
- In the macOS browser, **+** opens another tab for this chat. Each chat has an in-memory WebKit data store for the lifetime of the app. Hiding the panel leaves pages alive. The profile remembers tab order, selection and eligible HTTP(S) addresses. URL fragments are removed and credentials and common authentication queries are excluded. Other paths and query strings can contain private information. Reopening the panel restores addresses without loading pages. Press **Go** to revisit one. Logins end on Quit.
- An agent opening a new page in the displayed chat reveals the browser. Reading an existing hidden tab leaves the panel hidden. Tabs shown to the user and pages marked for handoff or delivery survive run cleanup. Unshown temporary tabs are eligible for cleanup. Agents can list, open, navigate, select, read text from and close tabs in their own chat.
- With the native Rust service, `browser.read().elements` exposes controls on the current top-level page. A handle can click its element, replace editable text or send one supported key chord. Each handle belongs to one chat, tab, document and observation. Inspect again after navigation or a fresh read. WebKit dispatches events inside the page. Sites that require trusted hardware events may ignore them. Fill checks the field after the edit settles. The desktop never retries uncertain input.
- On macOS, an explicit agent screenshot request captures the specified WebKit tab, including when hidden. The image can go to the selected model provider. The desktop checks tab ownership and rejects a page change or resize during capture. It limits PNG output to 3840 × 2160 pixels and 6 MB. The capture excludes the rest of the app and the desktop.

## Stage a private native build

For a release build from the checkout, follow the [Cargo staging instructions](NATIVE_HOST.md#stage-a-private-native-application-with-cargo). Use [the Rust host directly](NATIVE_HOST.md#stage-existing-native-executables) to package existing binaries. Use a desktop built with `bundled`. Keep the frozen worker, its `variant1-worker.json` and its adjacent `_internal` directory together. The host checks the worker, copies the public defaults and notices, and verifies the new package before publishing it. An occupied output path stops staging. Signing, installation and updates are separate steps.

The desktop driver is optional. From the checkout root, add `--desktop-driver-from "$PWD/bin/cua-driver"` to the host staging command to include the pinned driver. The host verifies the macOS signature and publisher before and after copying. Staging never launches or downloads the driver. Smoke mode keeps desktop control disabled.

For a private macOS smoke test, set `WORKER` to the absolute path of a matching frozen `variant1-worker`. Run these commands from the checkout root with Cargo's default target directories. Only the last command needs Node to drive the test window.

```sh
(
  set -euC
  cargo build --release --locked --offline -p variant1-host --bin variant1-host
  cargo build --release --locked --offline --manifest-path rust/desktop/Cargo.toml --features bundled,smoke
  trial="$(mktemp -d)"
  app="$trial/VARIANT-1 Native.app"
  host="$PWD/target/release/variant1-host"
  "$host" --stage-installation --desktop "$PWD/rust/desktop/target/release/variant1-desktop" \
    --worker "$WORKER" --out "$app" > "$trial/stage.json"
  "$host" --verify-installation "$app" --record "$trial/stage.json"
  VARIANT1_NATIVE_BINARY="$app/Contents/MacOS/variant1-desktop" \
    node scripts/test-rust-desktop.js --bundled --desktop-status --capabilities --browser --relaunch
)
```

This check starts outside the installation with deliberately invalid development overrides. It compares the live host and worker executables against the staged files, checks that the worker is frozen and verifies that the host selectors and secret store key stay out of Python cells. Build with `--features bundled` alone to omit the test driver.

| Location | macOS | Linux and Windows |
| --- | --- | --- |
| Desktop | `Contents/MacOS/variant1-desktop` | `variant1-desktop` at the installation root |
| App root | `Contents/Resources` | Installation root |
| Host and worker | `bin/variant1-host` and `bin/variant1-worker` under the app root | Same paths with `.exe` on Windows |

The launcher sets `VARIANT1_RUST_PACKAGED=1` and `VARIANT1_RUST_HOST_MODE=native` for the host. Its profile must live outside the installation. An incomplete installation stops at launch. Keep the desktop, host and worker from the same build.

## Scope and checks

Development and local staging checks run on Apple Silicon. The current scope includes text chat with inline files, provider keys, custom endpoints, supported account sign-ins, chat organization, project folders, per-chat text editing and local Git review on macOS, Windows and Linux, interactive PTY screens, line input and process logs, message search, clarification forms, basic tool activity, model selection, context usage, per-chat Mutation settings, tool catalog controls, scheduled tasks, appearance, desktop driver status, explicit macOS permission requests, voice settings, spoken replies, browsing and reviewed tab images on macOS, dictation in the macOS bundle and separate chat windows. Check platform availability for detached panels, agent control of desktop apps, browser permissions and speech provider installation. Verify the exact [release build](RELEASING.md) on each target system before publishing.

```sh
node --test scripts/test-native-desktop-package.js
cargo fmt --manifest-path rust/desktop/Cargo.toml -- --check
cargo clippy --locked --manifest-path rust/desktop/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path rust/desktop/Cargo.toml --all-features
```
