# Messages, attachments and recovery

[Desktop guide](../NATIVE_DESKTOP.md) · [Footer, usage and saved context](activity.md)

- [Read and copy replies](#read-and-copy-replies)
- [Read a long chat](#read-a-long-chat)
- [Write a message](#write-a-message)
- [Control a running chat](#control-a-running-chat)
- [Attach files to a message](#attach-files-to-a-message)
- [Mention a peer or tab in a message](#mention-a-peer-or-tab-in-a-message)
- [Finish saving an interrupted reply](#finish-saving-an-interrupted-reply)

## Read and copy replies

Assistant replies can include headings, lists, tables and code blocks. **Show source** switches to the original text and **Show formatted** switches back. Use **Copy code** for a code block or **Copy response** for the original reply. **Copy so far** copies the text received up to the moment you click.

With the chat focused and no text selected or editor active, press Command-Shift-C on macOS or Ctrl-Shift-C on Windows and Linux to copy the latest complete reply available on the current page.

For eligible HTTP and HTTPS links in a finished, formatted reply, choose **Review links…** to inspect the full destination. **Copy address** copies the URL. On macOS, **Open in browser** passes that address to your browser. Displaying the reply never opens a site.

The transcript shows local times, goal events and delivery labels such as **Steered** or **Follow-up** when the chat has that information. Older entries can lack these details. **Saved** refers to a saved chat reply. For a save warning or an unconfirmed result, check the chat history and the destination of any external action before retrying.

On macOS, **Play reply…** appears when the conversation is idle and the host confirms an eligible saved message, including a reply that just finished. [Review the voice, text and destination](voice.md#listen-to-replies-on-macos) before approving playback.

## Read a long chat

From the second prompt on a page, select **Ridgeline** above the transcript to show or hide the map. Each numbered peak represents a prompt, including one still in progress. More tool calls raise the peak. Hover to preview the prompt and call count, then click to jump there. The map opens automatically when there are at least three prompts and space to show them.

Use the arrows to move between prompts, or press **Shift+Up** and **Shift+Down** with the chat focused outside an editor. Choose **End** to follow the bottom of this page again. In small windows with at least four prompts, use the marks along the right edge. You can keep reading an earlier exchange as the current reply grows.

Choose **Earlier messages** above the conversation to view the preceding page in the main or detached chat window. The range shows where you are in the conversation. **Back to latest** returns to the newest messages. Reading older messages leaves the draft and model context unchanged.

To inspect a search result, select the chat in the sidebar, then choose **View match** above the conversation. A read-only excerpt shows the matching message with up to two messages on each side. Use **Prev** and **Next** to step through multiple matches. Long excerpts show the visible character range. **Close match** returns to the same page. This read leaves the draft and model context unchanged. Title-only matches and results without a verified message reference keep the usual chat navigation.

If the history changes or the connection is interrupted, choose **Reload history** when prompted. A message that exceeds the view’s size limit is marked in place. Its saved contents stay intact.

To inspect [saved views](activity.md#inspect-saved-context-for-this-chat), open **Settings → Tools → External context**. Use **Switch session…** to open another chat in this window and show its saved views. For a child agent, choose **Agent views…** and select the agent, or use **Open an owned child by ID**. The host checks that the agent belongs to the selected chat. Only retained cells and snapshots are available for agents. **Back to chat views** returns to the parent chat.

When [exporting a saved view](activity.md#export-a-saved-view), **Choose destination folder…** fills in a proposed path. Check the full filename, chat, agent if selected, and view before choosing **Create file**. Changing owners or losing the connection cancels a pending review. If the request already left the app, check for the file before trying again.

## Write a message

The editor grows as you type, then scrolls inside the composer. Press Escape to dismiss suggestions. If no model is ready, **Continue setup** keeps your draft and attachments.

Type `/` at the start of the draft or choose **+ → Commands**. Type `@` to find available peers and, on macOS, browser tabs. Use the arrow keys to highlight a suggestion, then Tab or Enter to accept it. Accepting a suggestion edits the draft. Sending is a separate action.

## Control a running chat

In an idle chat, send `/system-status` to check the local system without selecting a model. `/remember` is retired. The app omits arguments to either command from the chat. If the host can’t confirm that a turn was saved, check its history before sending the message again. VARIANT-1 won’t automatically repeat the turn.

During a turn, choose **Steer** to guide the next step or **Queue** for a follow-up after the current response. Press Enter or use the arrow beside **Stop**. The choice applies to this turn in this chat. **Pause** takes effect between steps, so a running request can finish first. **Resume** continues the same turn. **Stop** ends it and can leave waiting messages on hold.

In the main chat, open **Message queue** from the activity menu above the composer. In a detached window or a comparison chat, choose **Activity → Queue**, or click the count beside **Steer** and **Queue**. **Remove** drops a waiting instruction. **Continue** starts one held message when the chat is idle. If the tool catalog needs attention, dock the chat and use **Review tools**. Review any update or repair while the chat is idle and all queued messages are on hold. Choose **Continue** separately when ready.

If delivery is uncertain, **Refresh status** checks the original ticket without sending the text again. A confirmed rejection restores the instruction above any newer draft. If the host still cannot confirm delivery, check the conversation before using **Restore as draft**. Restoring text does not send it.

Use **Chats and windows** to see which detached chats are working, paused or holding messages. Choose **Activity** beside a title to inspect that window’s queue, child agents and goal. **Chat** returns to the conversation. Goal edits stay in the main window. From a chat in the main window, **Chats and windows → Peers → Directory → Open chat** selects a local conversation or brings its existing window forward. This does not send a peer message.

Tool activity groups calls by outcome, including failed, skipped and unconfirmed actions. Hover over a mark to identify a recent call and see its duration when available. Select it to inspect the result preview. Open **Tools** for the full list, **Failures only** to isolate failed calls and **All tools** to restore the list.

Set an objective in an idle chat with `/goal`. Once a goal is active, click its status above the composer to review it. You can also use **Chats and windows → Chat goal**. An optional token budget is checked between requests, so the last request can exceed it. Pausing a goal holds future turns. Editing, replacing and clearing a saved goal require a separate confirmation. Clearing the goal keeps the conversation.

In the main window, send `/goal` to open the goal editor, or send `/goal` followed by an objective to start a goal directly. **Exit goal** keeps the objective as a regular draft. If the chat already has a goal, review the replacement first. Wait for any active turn and queued messages to finish. Send attachments and mentions separately. The composer keeps the draft until the service confirms the goal, and keeps any edits you make while waiting.

Select **Context** or its percentage beside the model to inspect the latest or last known input. When available, the panel includes the measurement time, an estimated split between messages, tools and other input, the reply reserve and free tokens after that reserve. The estimate for the next request is separate.

Check **Session budget** for recorded tokens, provider calls, cost in USD and wall time in seconds. A saved session limit applies separately from the goal’s token budget. Recorded totals can include child tasks. A missing measurement means the usage is unknown.

A reached limit, pending child usage and a saved hold appear separately. A hold can remain even when the visible counts are below the limits, for example if a provider did not report a measurement. An invalid budget gets its own warning. After a turn or a refusal, select **Refresh usage** when the chat is idle. Refreshing reads the current values without changing a limit, sending a draft or resuming held work.

Cloud and local models can return **Reasoning**, a **Reasoning summary**, or both. Chat opens each passage as it arrives. Identical passages appear once. The text stays open while the agent uses tools, unless you fold it yourself. When the reply finishes, the headings fold automatically. Select a heading to read the passage again, even after reopening the chat.

The model and its reasoning settings determine what arrives. Some models send only a summary or no display text at all. VARIANT-1 cannot show a model's undisclosed internal reasoning. It keeps completed passages in local chat history, separate from the answer. Cancelling a turn removes its unfinished passages.

## Attach files to a message

Drop UTF-8 text files, PNGs or JPEGs into an idle chat. You can also use **+ → Attach files**. On Windows and Linux, enter a full local folder path, choose **Open**, select the files and choose **Attach** with the selection count. Use **Up** to go to the parent folder. Review the filenames and remove any file by clicking its chip. Send with a prompt or send the files alone. The draft stays with its chat until you send it or quit. The app reads each file when you add it. Remove and add it again to pick up edits.

Image previews and file sizes refer to the copy in the draft. With an empty message box, Backspace removes the last mention or, if none remain, the last attachment. To reference a project folder, choose **+ → Add folder reference** and Shift-click the folder in Files. This adds its path only.

If a rejected send would mix attachments or mentions with another draft, choose **Review held drafts** in the original chat. **Restore draft** returns it to an empty composer. **Swap drafts** keeps your current draft for later. **Discard held draft** removes only the reviewed draft. These choices never send a message. Held drafts stay in memory until you quit. The chat can hold three at once. Resolve a held draft before sending more at that limit.

To add a clipboard image, focus the message box and paste an image with Command-V on macOS or Ctrl-V on Windows and Linux. When the desktop receives image data, it creates a PNG in the draft. On macOS, **+ → Paste PNG image** also reads a PNG directly. Check the attachment before sending.

On Windows, choose a regular file from a local drive. Files on network shares, links and files inside linked folders are unavailable. If needed, make a local copy in a regular folder before attaching it.

The selected model receives the file contents. Check that you can share them with that provider. This flow keeps the file path local and sends the contents inline, without placing a copy in the project. Chat history shows the filenames. Normal provider and logging policies still apply.

Choose up to eight files with distinct names, including up to four images of 6 MB each. Each image must fit within 16,384 pixels per side and 48 megapixels. The combined text allowance is 100,000 characters including file labels, with 512 characters reserved per image. The entire encoded message must fit within 16 MiB.

This requires a native host that advertises inline attachments for the session. Send files in a new turn. Local commands, queued messages and steering do not accept them.

## Mention a peer or tab in a message

In a regular native main window, open an idle chat and choose **+ → Mention a peer**. Search the directory, check the exact name and peer ID, then choose **Add to draft**. The selected model receives the name and ID when you send. A mention does not contact the peer or read its messages.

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

Saving a reply never restarts the task. If work remains, check what happened at the destination first, then send a fresh request for the remaining work. A saved receipt alone cannot confirm an external action.
