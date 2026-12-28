# Windows, project files, Git and terminal

[Desktop guide](../NATIVE_DESKTOP.md) · [Messages, attachments and recovery](chat.md)

- [Arrange the workspace](#arrange-the-workspace)
- [Project files](#project-files)
- [Review local Git changes](#review-local-git-changes)
- [Use the terminal](#use-the-terminal)

## Arrange the workspace

Open **Project files**, **Review changes**, **Browser** or **Terminal** from the top bar where available. Each panel opens once and follows the selected chat. The heading shows the chat name. Select **×** beside Files, Review or Terminal to hide that panel. In Browser, **×** closes the individual tab.

Select the diagonal arrow in the tab strip to detach Files, Review, Terminal or [Browser on Mac](browser.md). **Pin** keeps that window on top. Choose **Dock**, close the window or press **Cmd+W** on Mac to return it to the workspace. Switching chats or reconnecting also returns chat tools to the main window.

The number on **Chats and windows** counts detached windows. Under **Panel windows**, select a name to bring that window forward, or choose **Dock** beside it. You can also find detached **Log monitor** and **Overview** windows here.

As you narrow the window, History becomes a drawer and the two left footer buttons switch to icons. Next, the center toolbar disappears and the History toggle moves to the left. At the smallest widths the workspace gives the chat the full width. Select a tool in the top right to bring it back, or widen the window to restore the layout.

Choose **Hide right panel** to put the tools away together. **Show right panel** restores them, or opens Files if none are open. The shortcut is **Cmd+Option+B** on Mac and **Ctrl+Alt+B** on Windows and Linux. Your edits and running terminals stay open.

Drag a heading to a side edge to place the panel in a column, or to the top or bottom of another panel to stack them. Drop in the center to swap positions. The white outline shows the resulting bounds. Release outside the workspace or press Escape to cancel. If a move would leave too little space, no outline appears and releasing leaves the layout unchanged.

Drag a divider to resize adjacent panels. Double-click it to reset the split. Double-click a tool’s chat heading to maximize the panel or restore its size. Right-click the heading for more options. Select the down chevron to minimize a panel to the bottom of the workspace, then select the minimized panel to bring it back.

Open **Workbench layout** to choose **Split panels**, **Tabbed panels** or **Reset panel layout**. When a split no longer fits, tabs appear automatically. Widening the window restores the split. Customized layouts follow their chat during this session. On a new project, Files opens when the folder becomes available.

Choose **Default**, **Focus**, **Terminal Deck** or **Quad** to arrange the tools. To reuse your own arrangement, enter a name and choose **Save layout**. You can save up to 16 layouts per profile. A layout remembers panel positions and proportions. Applying one won’t restore a web address, draft, terminal command or conversation.

Press **Cmd+K** on Mac or **Ctrl+K** elsewhere to search for a panel, layout, setting or chat. Select **Panels**, **Layouts**, **Settings** or **Chats** to narrow the results. Layout diagrams preview built-in and saved arrangements. Use the arrow keys and Enter to choose a result. **Escape** closes the palette. Use the sidebar search for text inside conversations.

On Mac, use **Cmd+J** for Files, **Cmd+G** for Review, **Shift+Cmd+L** for Browser and **Ctrl+`** for Terminal. Use Ctrl instead of Cmd on other platforms where those tools are available. Cycle through panels with **Ctrl+Tab** and **Ctrl+Shift+Tab**, or select one by number with **Cmd+1** through **Cmd+9**. With a docked tool focused outside a text field, **Cmd+W** hides it. **Shift+Cmd+T** reopens the last hidden tool.

### Use chat actions

Open **Chats and windows** in the top bar. Under **Current chat**, select **Chat goal**, **Message queue**, **Agents**, **Tool catalog** or **Context usage**. Each opens a focused dialog over the workspace. Close it with × or Escape to return to the same draft and panel layout. Availability depends on the host and the selected chat.

In **Agents**, bars on a shared timeline show which agents worked at the same time. Select a bar to inspect the agent. A running bar ends at the time of the last snapshot. Refresh for an updated view. Agents without usable timestamps remain in the list.

Choose **Refresh chat** from the same menu to check token usage, Mutation, the queue and goal status. Use **Cache → Manage kernels** in the footer to check Python sessions.

To work in two chats in the same window, open **…** beside another idle chat and choose **Open beside** or **Open below**. You can also drag the chat into the workspace. Each chat keeps its own draft. With the sidebar hidden, its button shows how many chats need input.

### Open a chat in its own window

On a native host that supports chat windows, open the left sidebar, select **…** beside an idle chat’s name and choose **Detach chat**. The chat, draft and unsent attachments move together. Selecting that conversation again brings its existing window forward. You can open another chat in the main window or detach a different conversation.

Use **Dock chat** in the chat window or its sidebar menu, or close the chat window when idle to return it. You can [steer, queue, pause, resume or stop a turn](chat.md#control-a-running-chat) in the window that owns it. Choose **Activity** there to inspect the queue, agents or goal. Finish or stop the turn before docking to change models, use dictation or edit a goal.

If ownership is uncertain, choose **Check status**. A connection loss returns unsent text and attachments to the main window when possible. Check the conversation before sending anything again. The app never automatically resends a message or reopens detached windows after a restart. Unsent drafts live in memory until you quit.

## Project notes and tasks

Choose a local folder for the chat. In the main window, open **Project notes** above the conversation list. **Find** searches messages in unarchived chats currently assigned to that folder. Select a result to read the matching message in context. Your ordinary **Chats** search and your unsent draft stay separate.

Use **Handoff** for progress and unanswered questions, **Decision** to record an outcome and its rationale, or **Instructions** for guidance you want to reuse. **Task** also has space for named checks. For example, save a task called *Reconcile refunds* with the checks *Compare the total to the source* and *List any duplicate IDs*. **Use last request** can fill an empty body from a visible prompt. Review the text, then choose **Save note**.

Saved notes stay in the local profile. Other chats assigned to this folder can read them. Only the originating chat can edit or remove one. Archiving the source or changing its folder hides its notes. Restoring the chat to the original folder makes them visible again. Deleting the source removes them from the list. Each chat can keep 32 notes across its folders.

Expand a note and choose **Use in draft** in an idle chat with an empty composer. Check the draft, destination and any billing information before sending. Notes never enter a model request automatically. Running a task still uses the normal tools and approval settings. Saved checks are instructions, never a claim that a test ran.

If a save is unconfirmed, use **Refresh** before trying again. A changed revision blocks the old draft from overwriting newer notes. Unsaved note drafts are kept in memory for their original chat and folder until you quit.

## Project files

When a chat moves between Windows and macOS or Linux, the saved folder may belong to the other system. Open the chat in the main window and select **Choose a local folder** in the sidebar or **Folder…** above the composer. Your draft stays in the composer until you send it. Finish any turn, resolve queued input and save or discard file edits. Enter the full path to an existing local folder and choose **Apply folder**. This changes the workspace for this chat and can restart Python. No files are copied. If another window changed the folder, select **Refresh project** and check the current location before choosing again.

Open **Project files** from the top bar and choose a project folder for this chat. Expand a folder to list its contents. Select a text file to open or return to its editor tab. Select **Files** to return to the tree. Each chat keeps its own tabs, even when two chats share a folder.

### Preview a file

Choose **Toggle preview** in the Files toolbar, right-click a file and choose **Open preview**, or use **Preview selected file** in the command palette. With a file row focused, **Space** opens or closes its preview. Use the arrow keys to move through rows, expand folders or return to a parent. **Enter** or a double-click opens a project text file in the editor. **Open** does the same in the preview.

Preview sits beside the list in a wide panel and below it in a narrower one. Drag the divider to resize it, double-click to reset or use **Expand preview** for the full panel. In a short tile, use **×** in Preview to return to the list. These controls work in detached Files windows too.

The preview shows a snapshot of the selected file, including unsaved edits in this chat when available. Select the file again to load a new snapshot. For Markdown, switch between **Rendered** and **Source**. Source views show line numbers and syntax highlighting for supported languages.

On Mac, select **+** beside **Files** to browse another folder without changing the project. These read-only tabs support the same tree, filters and previews. Switch chats to close them or select **Files** to return to the project tree.

### Find files and text

Select the magnifying glass to **Filter loaded files** by filename or relative path. With a file row focused, **Cmd+F** on Mac or **Ctrl+F** elsewhere opens the same filter.

Choose **Search project…** under the filter to include unopened folders in the current project. **Paths** ignores case. **Text** matches exact text in saved files and returns one result per matching line. Enter a query and choose **Search**. Choose **Stop** to cancel. Selecting a text result opens the matching line. If the file changed, search again. Save or discard an open draft before jumping to a line on disk. **Back to results** keeps your search.

Search runs locally and skips hidden entries, links, common build and dependency folders, and files the editor cannot read when searching text. It checks up to 512 folders and 4,096 files to a depth of 24, and stops at 250 results or a text budget of 32 MiB. The results indicate when a limit or unreadable entry made the search incomplete.

In the editor, use the magnifying glass or **Cmd+F** on Mac or **Ctrl+F** elsewhere to find exact text in the draft. **Enter** and **Shift+Enter** step through matches in either direction. Select the magnifying glass again to close Find.

### Work with project files

Right-click a file or folder to copy its relative or absolute path. To add a supported file to the current draft, Shift-click it or choose **Attach to chat**. This uses the saved file on disk. Save any edits you want to include first.

To mention a folder, Shift-click it or choose **Add folder path to draft**. Only its relative path is inserted. The folder’s contents stay on disk and the project selection stays the same.

Visible project listings and changes refresh in the background. A change on disk won’t replace an unsaved edit. Review the conflict before saving.

On macOS, right-click an entry to **Reveal in Finder** or choose **Rename…**. Close tabs for the file or for files inside the folder before renaming, including in other chats. Enter a new name in the same folder and confirm with **Rename**. A rename cannot replace an existing entry. **Move to Trash…** requires a separate confirmation and includes everything inside a selected folder. Use Finder’s Trash to recover the item. The command is unavailable in trial profiles.

On Windows, enter the full path to a local project, such as `C:\Projects\Notes`. Network paths and linked files are unavailable. If a save cannot be confirmed, keep your draft and check the file and any named backup before trying again.

Use **Save** or press Command-S on macOS or Ctrl-S on Windows and Linux while editing. **Reload** reads the file again when there are no unsaved edits. If the file or its folder changed on disk, the editor keeps your draft so you can copy it before reopening the file. If another program replaced the file, close its tab, refresh the folder and open the replacement. Hiding the Files panel leaves tabs open. Closing a changed tab or quitting asks before discarding edits. Unsaved drafts live in memory and cannot survive a forced exit.

This editor opens existing UTF-8 text files up to 512 KiB. It skips symbolic links and refuses hard-linked files, privileged files and binary content. Each chat and project can have up to 16 open tabs.

For Markdown, choose **Preview** to see the current draft without saving it. Switch back to the editor to make changes. On macOS you can also browse a local PDF one page at a time. PNG, JPEG, BMP and ICO previews offer **Fit** and **Actual**. Actual size maps one image pixel to one screen pixel. Images are limited to 6,000,000 bytes, 8,192 pixels on either edge and 16,777,216 pixels total. Animated PNGs are unsupported.

### Select a folder on Windows or Linux

Choose **Browse…** in **Manage chat** or **Choose…** beside a profile path in **Compare profiles**. Enter a full path and select **Open**. Windows accepts local drive paths such as `C:\Projects`. On Linux, opening a mounted location can contact its storage provider.

Select a folder to open it or **Up** to see its parent. The picker checks up to 4,096 entries in one folder and skips links. You can always type the path directly. **Cancel** leaves the field alone. **Use folder** fills the field after checking that the folder still matches. Review the path, then select **Apply folder** or **Compare**.

## Review local Git changes

Choose **Review changes** in the top bar. The chat must have a project at the root of a local Git repository or linked worktree. **Uncommitted** includes both **Unstaged** and **Staged**. Pick one group or use **Filter changed files** to narrow the list by path. A file with edits on both sides appears once in each group.

From **Uncommitted**, choose **Group by folder** for collapsible directories, or sort by path, filename or status. **Git order** restores the original order. Open a file and use the arrows beside its position to move through the visible files. **All changes** returns to the list.

Wide panes show the original on the left and the new version on the right. Choose **Inline** to see both in one column, or **Split** to return to side by side. Narrow panes use one column. Stronger shading marks the changed text within paired lines. Select a current working line, on the right in Split, to open it in Files after verification. Removed lines and historical comparisons stay in Review.

Each **@@** heading starts a group of nearby edits called a hunk. Select the heading to fold or expand it. When there are several, use the hunk arrows to jump between them or **Fold all** to scan the headings. Increase the number of context lines to see more surrounding code. **Pin diff** keeps one comparison above the next. Try pinning the staged version and opening the unstaged version of the same file.

**Refresh changes** reads the project again, keeping the filter, context and both open comparisons where the same changes still exist. Review also checks for changes while visible. Switching chats clears the open comparisons, even when both chats use the same project. Select **View** to inspect the new chat’s project.

Select the branch name or **Uncommitted → Branches & commits…** for history. Search **Branch** for a local or remote-tracking branch, then choose **Base**. When available, Review suggests the local remote HEAD or a repository-local default branch. **All commits** shows the net diff from the common ancestor to the selected branch. This leaves your checkout unchanged. A comparison needs one common ancestor and a full local history.

Browse **Since common ancestor**, **Full branch history** or **All branches**. Filter loaded commits by subject, author, ID or date. Right-click a commit to copy its ID. Select individual commits or Shift-click a range of visible results, then choose **Compare selected**. Earlier selections outside the filter still count. Each commit contributes its own edits against its first parent, including edits later undone. A root commit compares against an empty tree. Filter the comparison by path and use the file arrows to move between matches. **History** returns to your selection. **Changes** returns to the working tree. Refreshing branches resets the selection.

On macOS, close editors for the file and save other drafts before changing the index. Review the project, path and exact changes, then confirm within 45 seconds. If the review expires or the file or index changes, refresh and review again.

- **Stage hunk…** or **Unstage hunk…** on a heading changes only that hunk in the index. Other edits and the working file stay intact. These controls appear on modified files with at least two independently verified hunks, unchanged file mode and UTF-8 text with LF endings and a final newline. If increasing the context joins nearby edits, reduce it to separate them again.
- **Stage file…** or **Unstage file…** applies to the whole file.
- **Discard…** replaces the entire working file with the staged contents. **This cannot be undone.**

These actions are available in a regular local checkout outside trial mode. Use Git for linked worktrees, history, unsupported changes and other platforms.

Review runs the system Git executable on demand using a private temporary copy of the index. It skips submodules, hooks, custom filters, external diff tools and personal Git settings. This can change how files with filters or global ignore rules appear. Uncommitted renames appear as separate additions and deletions. Review does not include unsaved drafts or fetch remote updates.

On Windows, use a local drive and the standard Git for Windows installation under `Program Files\Git\mingw64\bin`. Per-user and portable installations may be unavailable. For a linked worktree, check the recorded paths in both directions. If your checkout uses line-ending conversion, compare the result in Git for Windows before acting on unexpected differences.

The panel loads history in pages of 50 up to 10,000 commits, with up to 200 distinct tips in **All branches**. Select up to 100 commits at a time. The panel supports up to 2,000 changed entries per comparison and UTF-8 previews up to 512 KiB per file. Binary files, conflicts, nested repositories, oversized output or a changed index can require review in Git.

## Use the terminal

With the native Rust service, open **Terminal** on the top bar to see the current chat’s terminal sessions and process logs. Opening the panel only reads status and output. Older hosts that can’t verify the process ID and revision allow read-only access. Choose **Open terminal** or **+** to start a shell in the chat’s project folder or workspace. Switch sessions using the numbered buttons on the left. Hover over the folder name for its full path.

Choose **Split terminal…** beside Find to watch a second terminal or process from this chat. Choose a numbered session or **Open new terminal beside**. The views stack in a narrow panel. Drag the divider or double-click it to reset. If the panel is too short to show both sessions, enlarge it to see the second view. Only the active view accepts input or process controls. Send or clear an unsent line before choosing **Switch**. The **×** on the watching view closes the split and leaves the session running.

Select **Find in terminal output** or use **⌘F** on Mac or **Ctrl+Shift+F** elsewhere while Terminal has focus. The search covers the active view’s retained output, including wrapped lines. **Aa** matches case and **Word** matches whole words. Use **Enter** and **Shift+Enter** to step between the most recent 1,000 matches. **Escape** closes Find. The query stays in the desktop. The down arrow returns to the latest output.

The session shows **PTY** for a pseudoterminal or **Pipes** when the host uses pipes. Type one line and press Enter or select **Send**. Commands run with your account permissions. Avoid entering secrets because commands and output may be saved. Pipes and process logs use plain text. The panel loads the last 64 KiB when you select a session and retains up to 192 KiB of recent text.

For a live PTY owned by this chat on a host with guarded input, click the terminal screen to type directly. Arrow keys, function keys, Tab, Escape and Control shortcuts go to that session. Drag to select text and use **Copy**. Review a multi-line paste before sending it. The limit is 16 KiB. The desktop normalizes line endings, respects bracketed paste when requested and never appends an extra Enter.

The screen handles colors, cursor positioning, erasure, scroll regions, alternate screens and basic Unicode widths. Mouse reporting, automatic replies to terminal queries and clipboard changes requested by program output are disabled. Resize explicitly when needed. If you switch chats, lose ownership or see an unconfirmed write, inspect the output before typing again.

To bring terminal output into the current chat, select the text and choose **Draft…**. With a selection on the live terminal screen, **⌘L** on Mac or **Ctrl+L** also opens the review. Without a selection, **Draft…** previews recent output. The preview includes at most the last 12,000 characters. Check for secrets and verify the chat title before you choose **Add to draft**. This appends the preview without sending a message. **Cancel** leaves the draft alone. If the draft changes or the review expires, review the output again.

**Clear** removes local scrollback for the selected terminal. It leaves the live screen, running program and saved output intact. Returning to the session can show saved output again.

**Interrupt** signals the selected session immediately. **Close…** for a terminal and **Stop…** for a process require confirmation. **Hide** leaves running sessions alone. Choosing an unrelated session clears unsent text. If you lose the connection, check **Refresh** and the session’s output before trying again. Reconnecting never resends input. After quitting and relaunching you can review retained output from stopped sessions.

When **Resize…** is available, check the selected terminal’s process ID and current size. Choose **Fit** to fill in the columns and rows that fit the pane, or enter a size yourself. If the available space changes before confirmation, choose **Fit** again or enter a manual size. Only **Resize** applies the change. Programs may redraw their output. **Back** cancels the review. Moving a split or resizing the app leaves the terminal size alone. If the change is unconfirmed, use **Refresh** to check the size before trying again.
