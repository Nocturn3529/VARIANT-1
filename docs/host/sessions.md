# Chat lifecycle, turns and saved context

[Host guide](../NATIVE_HOST.md) · [Messages, attachments and recovery](../desktop/chat.md)

- [Read earlier messages](#read-earlier-messages)
- [Current boundaries](#current-boundaries)
- [Check activity before closing](#check-activity-before-closing)
- [Deleting a chat](#deleting-a-chat)
- [Mentioning a peer or browser tab](#mentioning-a-peer-or-browser-tab)
- [Interactive turns and context](#interactive-turns-and-context)

## Read earlier messages

Opening a chat returns its newest 1,000 visible messages at most. The host limits the serialized messages array to 4 MiB. If an individual message exceeds that limit, the display includes its ID, role and time with `content_omitted: true` and a short notice. The stored message stays intact. Reading a page does not send a turn or change the model context.

The top-level `history_page` on `chat:session` has schema `variant1.history-page.v1`. Its zero-based range includes `start` and excludes `end`. The count in `total` covers visible messages on that branch. When `has_before` is true, use `before` once on the same socket to fetch the preceding 100 messages at most. Send exactly `type` set to `chat:history:before`, a fresh `request_id`, the current `session_id` and `before`. A successful `chat:history:page` echoes those three fields and includes `ok`, `messages` in conversation order and the new `history_page`. At the beginning, `has_before` is false and `before` is null.

A new session read, window handoff, chat switch, changed branch head or reconnection invalidates the old cursor. On `history_stale`, reload the current session before trying again. On `history_unavailable`, the host could not read that page safely. It returns no partial rows. Reloading history does not retry a message.

To inspect a search hit, include a fresh string `request_id` of 1–512 characters with `chat:search`. Match both the query and the returned request ID. For a message result, send `chat:history:around` with its `session_id`, `node_id`, `branch_id` as `expected_branch_id`, the query and a new request ID. A title result has no message to inspect.

The `chat:history:window` response includes the matched message and up to two messages on each side. Each excerpt has up to 4,096 characters. Use `text_offset` and `text_total_chars` to identify omitted text. A mismatch returns `history_node_unavailable` with no messages. Viewing this excerpt preserves the cursor for earlier messages and sends nothing to a model.

### Search the current project

A regular main connection advertising `hello.project_search_version = 1`
can request a read-only search. The desktop offers this search under
[Project notes](../desktop/workspace.md#project-notes-and-tasks).
The ordinary chat search retains its existing scope. Get a fresh `chat:session` for the
chat in this window. When it has a project, use its `id`, `branch_id` and
`project_revision` in the request.

```json
{
  "type": "chat:search:project",
  "version": 1,
  "request_id": "read-1",
  "session_id": "<viewed chat>",
  "expected_branch_id": "<current branch>",
  "project_revision": 1,
  "query": "release checklist",
  "limit": 10,
  "offset": 0
}
```

Match `chat:search:project:results` to the request, chat, branch and revision.
Only visible messages from live, unarchived chats currently bound to the
same stored project root qualify. A chat reassigned to a project brings its
history with it. Results identify the chat, branch, node, role and time.
Pages contain 1–30 matches and cover at most the first 500. Use the returned
`next_offset` until it is null. Each page takes a fresh snapshot, so restart
the search after history or project changes.

A detached window, trial, changed owner or stale binding cannot use this
request. If the capability is missing or the read fails, stop. Ask the user
before broadening to ordinary chat search. The host does not add search
results or repository instructions to a prompt. Inspect project guidance in
Files, then select what to include and review any actions separately.

### Save and reuse project notes

A regular main window advertising `hello.project_notes_version = 1` can use
`chat:project:notes`. Send the same version and identity fields as project
search with a new request ID. Replace the search terms and pagination fields
with an `operation` object.

| Action | Operation fields |
| --- | --- |
| `list` | `action` and `offset`, starting at zero |
| `save` | `action`, `revision`, `id` (empty for new) and `entry` |
| `remove` | `action`, `revision` and the saved `id` |

Each entry has a `kind` of `decision`, `handoff`, `instruction` or `task`, a
single-line `title` (up to 80 characters), a `body` (up to 4,000) and
`checks` (up to 1,000, empty for other kinds). Store user-reviewed text
only. This API never runs a command or sends text to a provider.

`chat:project:notebook` returns the request ID, session, branch, project
revision, the source chat's notebook `revision` and `full` flag, and a page
of up to 16 items with `offset` and `next_offset`. A write returns the first
page and advances the revision once. Only the originating chat can update
its own notes, with a matching revision. A chat can store up to 32 notes
in its session state. The list requires both the recorded and current
project to match the viewing chat. Archived and deleted sources are omitted.
On a stale binding or an uncertain write, request fresh state before any
new decision. Never resend the write automatically.

## Current boundaries

The Rust listener binds IPv4 loopback, publishes its own PID and desktop owner in the port record, and authenticates the WebSocket and shutdown request. It watches the desktop owner. Quit drains turns and stops owned processes.

### Move an idle chat between windows

On a native host advertising `hello.chat_windows`, a second window can share the running host. The main socket must have opened the chat. Open a second authenticated socket with `view_role=detached_chat`, the URL-encoded `view_chat_id` and `view_handoff=1`. Check the returned role, exact ID and `view_handoff` flag. Read the session on that socket. Its `submission_origin` identifies this window for one transfer.

The main socket sends `chat:window:detach` with `session_id`, a new `request_id` and that `window_id`. Wait for the matching `chat:window:state` on both sockets. A successful `detached` response transfers admission for that chat to the second socket. Re-read the session to refresh attachment availability. The main window can still work in another chat. Either participant can request `chat:window:return` with the same session and window IDs and a fresh request ID while the chat is idle. A successful `docked` response retires the detached connection's authority.

After a lost response, request `chat:window:get` with the session ID and a fresh request ID. Keep the draft in one place until the state is confirmed. A disconnect ends the transfer. Refresh the session and check the ticket if delivery was uncertain. Never resend an uncertain submission automatically.

## Check activity before closing

When `hello.exit_activity` is true, the main window can send
`desktop:exit:activity` with only a fresh lowercase, hyphenated UUIDv4
as `request_id`. The matching `desktop:exit:activity:result` covers the whole
host, including detached chats. It counts active chats, queued or parked
inputs, active background jobs including model downloads, terminals,
processes, busy and idle Python workers and active messaging connections.

The counts can overlap. An idle worker can still hold in-memory variables.
A missing or late reply, `ok: false`, or a malformed count leaves activity
unknown. The read uses the existing input queue and in-memory records.
It does not reserve the host, interrupt a task or stop new work. Check local
drafts and unsaved edits separately before closing.

An authenticated `POST /shutdown` closes admission for scheduled work.
If a Python worker may still need to stop, the native host adds
`X-Variant1-Kernel-Drain: pending` to its `202` response. The desktop then
allows its host up to 90 seconds to exit, including time for any configured
checkpoint. It stops waiting as soon as the process exits. The usual limit
is nine seconds. The header can also appear when the worker count is
unavailable. It says nothing about whether a checkpoint was requested or
saved. Check the chat's Python settings and the last checkpoint result
after restarting.

## Deleting a chat

The native desktop can request a deletion review from the regular main window for the current idle chat. A trial or detached window cannot approve it. The review names the chat and counts every affected branch, including any hidden by the current filter. Deleting a conversation’s default branch removes all its live branches. Deleting another branch leaves its siblings intact. Check for drafts, edits, other windows, parked input and pending replies before deleting. If another main window or an affected detached window is open, close it first.

When the greeting advertises `session_delete_review`, send `chat:delete:review` with the exact `id` and a fresh lowercase UUID v4 `request_id`. The `chat:delete:result` reply includes the scope, title, affected IDs and a single-use `review_id` valid for 30 seconds. Back sends nothing. To confirm on the same connection, send `chat:delete:confirm` with the same `id`, the `review_id`, a new `request_id` and `approved` set to true. The host checks the window, branch set, conversation and session versions, transcript heads, idle turns and input queues again at commit. If the review expires or anything has changed, refresh and review again.

A successful confirmation returns the affected IDs and `next_id`, then the updated chat list and the selected session. If the result is missing or unconfirmed, refresh the list before taking further action. Never resend a confirmation automatically. A successful response with `cleanup_pending` set to true means deletion committed and the host is still retiring resources. The host retries unfinished cleanup in the background and at startup. Project files, worktrees and saved desktop browser tab addresses stay on disk.

The older Electron action `chat:session:delete` accepts the unmarked `id` and `request_id` form. It stops active work and records deletion before retiring kernels, scoped tools, connected servers and child jobs. Both hosts refuse review fields on that action. The [review tests](../../worker/tests/chat/test_deletion_review.py) and [compatibility tests](../../worker/tests/chat/test_deletion.py) use disposable profiles.

## Mentioning a peer or browser tab

When `chat:session` advertises `draft_mentions`, the regular main window can send up to eight entries in `chat.references` for the current idle chat. Each entry needs that chat’s `owner_chat_id`. These entries can accompany inline attachments. Queued input, commands, legacy tab references and file paths cannot be mixed with them.

- A `peer_mention` carries the selected `peer_id` and `display_name` from the peer directory. Collapse whitespace in the name to single spaces. The host checks both fields again and appends the name and ID to the prompt as plain text. The model and transcript receive that text. Choosing a peer sends no message to it.
- An `embedded_tab` carries the exact `tab_id`, `document_epoch`, `title` and `url`. Only a loaded document in the same desktop’s built-in browser is eligible. The URL must be HTTP or HTTPS, with at most 2,000 characters and 8,192 bytes. A login in the URL, a fragment or a recognized sensitive query name disqualifies it. Check the entire title and address before sending. Both go to the model and can remain in history. Checking the reference reads the tab list. It does not open or read the page.
- A missing or changed reference prevents the turn from being sent. Refresh the directory or tabs and choose again. Python rejects these two native reference kinds so a mismatched request cannot silently send the rest of the draft. Older Electron browser mentions keep their existing behavior, including an unavailable notice when a tab has changed.

## Interactive turns and context

An input ticket identifies one user message. A steer or follow-up delivered
mid-turn keeps its own ticket even when tool results separate it from the
first message. Keep the original ticket, run and admission when you reconnect.
A `done` frame can include `persistence_warning` if the host could not confirm
an input receipt, cell history or a checkpoint. Check the saved chat, the
execution record and any external changes before deciding what to do next.
An incomplete record alone cannot tell you whether a tool ran.

### Switching models near the context limit

An explicit model selection (`mode:set`) can request a recap from the
current model before switching. The host keeps recent messages and tests
whether the projected history fits the target. A failed recap leaves the
original history available. A recap changes what the model sees. It does
not delete the original messages from the saved chat.

A successful selection can still leave too little room for the next turn,
especially with a small context window. The next request also includes
the current instructions, tools and user input. If that request exceeds
the budget, the host stops before dispatch. It does not retry or pick
another provider automatically. Select a larger context window or start
a new chat if the retained history already fills the available space.

### Inspect saved context

To inspect evidence in the current chat, send `external-context:request` with
the current `chat_id`, a fresh `request_id` and the chosen `operation`. Match
all three on `external-context:result` from the same connection. Discard late
results after changing chats. For the chat's own records, omit `child_id` and
check that each `source_chat_id` matches the chat.

- `views` lists saved views, newest first. Pass its opaque `next_cursor` as
  `after` for another page. `status` returns counts for one `view_id`.
- `capture` saves a new view of the currently retained records. `refresh`
  takes a `view_id` and saves another view. Both persist in the profile,
  including a trial copy. Check the saved list after a lost reply.
- `read` and `search` take a `view_id`, an optional `kind` of `message`,
  `cell` or `snapshot`, and a numeric `after` starting at zero. Use the
  returned cursor for later pages of the same query. Search accepts up to
  1,000 characters. It covers retained text and snapshot metadata.
- `expand` takes a `view_id`, a `source_id` from that view and an `offset`
  in Unicode characters. Use `next_offset` for the next portion. For a
  Python cell, `part` selects `source`, `result`, `text` or `output`.
  Looking up a saved cell does not launch a kernel or rerun code.

### Export a saved view

Offer `export` only in the native main window when both `context_export`
and `context_export_owner` are `true` in its current `hello`. The second flag
indicates that the host checks window ownership when saving. Keep the
viewer available on older hosts. Load the chat on this connection first.
If the chat is detached, dock it before exporting. After reconnecting or
moving the chat between windows, review the export again. A trial can
write the file outside the copy.

Show the operator the saved view, format and full destination before asking
for confirmation. The export includes retained text, which can be sensitive.
It omits referenced binary files.

- Send the current `chat_id`, the saved `view_id`, a fresh `request_id` and
  `format` (`markdown` or `jsonl`). Include `user_initiated: true` and
  `overwrite: false`. If supplied, `session_id` must match the chat.
- Use exactly the same approved absolute filename for `path` and
  `approved_path`. Choose a new file outside the active profile in an
  existing directory. Ask for a corrected path if it has a trailing
  separator, empty component, `.`, `..`, surrounding whitespace or hidden
  controls. On Windows use a local drive. On macOS the receipt may show
  the equivalent `/private` path for `/tmp`, `/var` or `/etc`.
- Check the matching success receipt for the view, format, saved path,
  `bytes`, `sha256` and `omission_count`. A refusal uses
  `context_export_refused`. If the file already exists,
  `context_export_exists` leaves it in place.
- A lost reply or `context_export_unconfirmed` with
  `outcome_unconfirmed: true` means the file may already exist. Inspect
  the destination before making another choice. Never retry automatically
  or fall back to the older export route.

### Inspect what changed in one turn

When `hello.turn_changes_version` is `1`, the current chat owner can inspect a run from the displayed branch. Open the session first. Keep its `id`, `branch_id` and `project_revision` together, including revision zero for a new chat without a project. An attached window owns this read until the chat returns to the main window. Trial profiles and gateway chats cannot use it.

Send exactly four fields. Use the saved assistant’s `run_id` and a fresh `request_id` of 1–128 ASCII letters, digits, underscores, hyphens, dots or colons.

```json
{"type":"chat:changes:get","session_id":"chat_example","run_id":"run_example","request_id":"inspect-1"}
```

Match the `chat:changes` reply by session, run and request. A successful reply has `ok: true`, the current `branch_id` and `project_revision`, `items` and `truncated`. Discard replies for a previous connection, window owner, chat, branch or project revision. A rejected read returns no evidence. Reload the session on `changes_unavailable`. Reading this report never submits a user message, runs a cell or repeats a tool.

Each item has a stable opaque `id`, `kind`, short `label` and `status`. Unconfirmed effects (`unknown_effect`) and pending dispatches come first. Other statuses are `ok`, `error` and `cancelled`. Status describes the recorded operation. The separate `verification` field describes a fresh read when available.

| Kind | What the host can show |
| --- | --- |
| `patch` | A reviewed patch with a matching committed journal receipt. Each file has an `action` of `add`, `update` or `delete` and may have a project-relative `path`. Approval alone cannot establish a write. |
| `cell` | The ledger `sequence`, `generation` and available `execution_count`. The host returns the result `artifact_ref` after checking its chat grant, digest and execution identity. A `result_preview` of up to 800 characters must match both the public step and the redacted cell result. |
| `artifact` | A recorded output or explicit artifact save. A verified `artifact_ref` uses `artifact://sha256/` followed by 64 lowercase hexadecimal digits. For an export with a path, verification describes the saved file. |
| `check` | An observed command exit with `exit_code`. The label distinguishes an explicit command check from an ordinary exit. Even a zero exit cannot certify later file contents or the correctness of a calculation. |
| `tool` | A dispatch or failure with limited evidence. No arguments, command text, source, raw output or private error details are returned. |

`current` means the bytes matched the recorded digest at read time. For a deletion it means the filename was absent in the same verified parent. A different result or a reappearing file is `changed`. An expected file absent from a verified parent is `missing`. An older project binding or a superseded result for the same path is `earlier`. An unsafe, oversized or insufficiently documented target is `unverified`. The host checks project and parent identity and refuses links. Switching away from a project and back changes its revision.

The report returns at most 64 items. Project reads share a 16 MiB budget and scoped artifact checks share 8 MiB, with 512 KiB per cell result. A partial list sets `truncated`. Older history may have no usable evidence. An empty report cannot exclude side effects. Ordinary Python writes, terminal edits and unrelated workspace changes are never attributed to a run by timing alone. Inspect uncertain effects before choosing any further action.

### Python results and continuation checks

The model receives a compact JSON result for each completed Python cell. This includes the chat, execution and generation identifiers, status, execution count and output text. Errors, artifact references and termination requests accompany the result when present. Shortened output includes truncation details and the available evidence reference. Full records, including runtime metadata and namespace changes, stay in local kernel history. A failed history write sets `history_available` to false in the reply. Category-only selections keep their own response format.

- Reconnect with `chat:execution:get` using the original ticket, run and admission. The response includes the queue, active pause state, known tool outcomes and settlement. Do not send an uncertain tool call again. Pause applies at a safe boundary. Steering input precedes queued follow-ups. After cancellation a parked message needs explicit continuation with the current queue revision.
- A submitted goal can continue after a successful, durable turn while its owner is connected. Stop pauses the goal. Usage is attributed at each model request. A completed or budget-limited goal cannot start another automatic turn. An assignment can submit an outcome in its own child interpreter. A child report records the source of the claim without certifying the result.
- The session budget applies to the chat across goals. Read `budget_limits`, `budget_used`, `continuation_state` and `budget_blocker` from the current session’s `runtime` or request a fresh snapshot with `chat:runtime:get`. Match the chat and request before displaying a refresh. A hold can reflect a reached limit, a saved pause or pending child usage. The host includes settled child charges in the parent’s totals. Missing usage leaves the amount unknown. An invalid budget can block new turns even when both counter maps are unavailable.
- `session.context()` captures a scoped view of the transcript and kernel records. Use `view.search(query="fixture")` and `view.expand(source_id=...)` on that view. Refresh creates another view. The operator protocol `external-context:request` can export a selected view from the main window to a new file. It requires an explicit `user_initiated` action, the same absolute destination in `approved_path` and `path`, and a `view_id`. Choose `jsonl` or `markdown`. Existing files are preserved.
- A model input that exceeds the configured budget stops before dispatch. The composer distinguishes the latest measured input from the estimate for a later request. The current workspace and tool information are rebuilt for each request and stay out of the saved transcript.
