# Child agents, Python and approvals

[Desktop guide](../NATIVE_DESKTOP.md) · [Tools, permissions and plugins](../host/tools.md)

- [Inspect child agents](#inspect-child-agents)
- [Choose what Python saves](#choose-what-python-saves)
- [Manage a chat’s tools](#manage-a-chats-tools)
- [Review a desktop action](#review-a-desktop-action)
- [Review proposed file changes](#review-proposed-file-changes)

## Inspect child agents

Open **Chats and windows → Agents** in the current native chat, or select **Agents** in a detached chat. The list shows up to 100 child agents, including nested agents and blocked outcomes. Select **Inspect** to read an agent’s task, reported outcome and up to 50 recent operations. The report comes from the agent. Verify important results independently.

**Native tool receipts** shows up to 50 tool requests from the selected agent’s current run, newest first, when the host can verify them. Each row shows the tool and its status. **Pending** means no final outcome was recorded yet. **Effect unknown** means the host could not confirm what happened. Missing receipts do not establish that a tool was unused. Inputs and results stay out of this view.

Use **Refresh list** after an update. Details are unavailable during cleanup. These views cannot send instructions or change a run. Select **Chat** in a detached window to return to the conversation.

## Choose what Python saves

Open **Cache → Manage kernels** in an idle chat on the native Rust service. **Use app defaults** follows future default changes. **No checkpoints** disables saving and automatic restore. **Save checkpoints** saves eligible variables locally when Python closes. **Save and restore** also tries to restore them the next time Python starts. Review the choice and select **Apply settings**. Existing checkpoints remain in place.

**Manage kernels** also lists live sessions. When the worker reports memory use, hover over the graph for the recent sample count and peak. The graph starts over for a new process or generation. Choose **Open chat** to switch to the session’s chat when it is available in the main window. To act on that kernel, review the controls in the owning chat.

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

With the native Rust service, open **Chats and windows → Tool catalog** or choose **Context → Tools** beside the model. Expand a category to see its tools and availability. **Release details** shows the saved catalog and, when different, the current release. Finish the current turn and pause any active goal first. **Reset tools** requires an empty queue.

In the main window of a regular profile, choose **Review tools** in the message queue. If every message is **On hold**, Python is already closed and the catalog needs an update or repair, review the held message count and confirm the catalog change. While messages are on hold, the catalog panel cannot close Python for you. A changed queue or expired review requires a fresh check. The messages stay on hold. Choose **Back to message queue** and use **Continue** only when you’re ready to send.

- **Reset tools** keeps the same catalog. It clears the selected category and revokes grants and saved tool references. When Mutation can write, active slots return to their original versions or empty slots. With Mutation off or frozen, activated tools stay in place. Drafts and version history survive. A host that supports reset while Python is idle keeps ordinary variables in the running process.
- **Update catalog** is offered for incompatible releases. It removes native category history, grants, activations, drafts, versions, trial and run records, and receipts for this chat, even with Mutation frozen. The native authoring preference is kept. For a legacy Python catalog the original stays intact and native authoring starts off.
- **Repair catalog** appears when the saved custom tools fail verification or the older Python catalog changed. Repair uses the current release, which may already be installed. It clears the selected category and grants, archives the existing custom tool records and turns off Mutation writes for this chat. Saved tool references stop working. If the reason changes during review, start a fresh review.
- With an empty queue, **Close Python** appears first if the operation requires a stopped process. Closing Python can lose in-memory work and has its own confirmation. Review the refreshed catalog separately before changing it.

Each confirmation lasts 30 seconds. Escape or **Cancel** dismisses it. Switching chats, a changed revision or a disconnect invalidates it. Refresh after an uncertain result. The desktop never retries a change automatically.

## Review a desktop action

`computer.focus` verifies which window is already in front. If you want
to share a particular window, bring it to the foreground yourself and
check its identity in the review. The operation cannot switch apps.
An ambiguous title or an unverified foreground window cannot produce
a successful focus result.

The native Rust service asks the main window for permission before each desktop operation. Even listing windows can share app and window titles. Check the chat name, the action, the target window, any text or keys and whether the agent will receive window text or a screenshot. The review shows typed values as quoted plain text. Decline requests that involve sensitive information.

Scroll to the end of a long review to enable **Allow once**. The decision applies only to that operation. **Decline**, Escape or clicking outside the review cancels it. The request expires when the timer runs out, the run ends, the chat changes or the connection closes. If confirmation is lost, check the target app before asking again. The desktop never retries an approval. System permissions are managed separately under **Settings → Desktop control**.

## Review proposed file changes

With the native Rust service, an `apply_patch` proposal opens in the main window for the active chat and turn. Check the project folder, kernel generation and project revision. Use **Next file** and **Previous** to inspect every affected path and its changes. The preview uses plain text and marks CRLF line endings. **Apply once** becomes available after you reach the end of each file. The host checks the project and file versions again before writing. The tool result reports whether the write succeeded.

**Decline** or Escape refuses the proposal. The review also expires if the timer runs out, the chat or run changes, or the connection closes. The desktop never resends approval after a lost reply. Check the files before trying again if confirmation was lost.
