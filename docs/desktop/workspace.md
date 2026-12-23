# Windows, project files, Git and terminal

[Desktop guide](../NATIVE_DESKTOP.md) · [Messages, attachments and recovery](chat.md)

- [Arrange the workspace](#arrange-the-workspace)
- [Project files](#project-files)
- [Review local Git changes](#review-local-git-changes)
- [Use the terminal](#use-the-terminal)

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
