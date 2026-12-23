# Messages, attachments and recovery

[Desktop guide](../NATIVE_DESKTOP.md) · [Footer, usage and saved context](activity.md)

- [Read and copy replies](#read-and-copy-replies)
- [Read a long chat](#read-a-long-chat)
- [Control a running chat](#control-a-running-chat)
- [Attach files to a message](#attach-files-to-a-message)
- [Mention a peer or tab in a message](#mention-a-peer-or-tab-in-a-message)
- [Finish saving an interrupted reply](#finish-saving-an-interrupted-reply)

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

If the task cannot resume here, [check the profiles before switching back](start.md#compare-an-original-profile-and-a-trial). Electron may have an earlier version of the chat. A saved receipt alone cannot confirm an external action. Check delivery at the destination and keep both profiles. Never replace a newer profile with an older copy.
