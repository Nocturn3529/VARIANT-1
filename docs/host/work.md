# Automations, workers and recovery

[Host guide](../NATIVE_HOST.md) · [Manual chat and automation checks](../desktop/manual.md)

References to Electron and the Python host describe older builds and their
saved profiles. The [current app](../NATIVE_MIGRATION.md) runs Rust services
and keeps CPython for worker tasks.

- [Automations and child runs](#automations-and-child-runs)
- [Scheduled jobs and tool resolution](#scheduled-jobs-and-tool-resolution)
- [Worker controls and background work](#worker-controls-and-background-work)
- [Interrupted work when changing hosts](#interrupted-work-when-changing-hosts)

## Automations and child runs

- Child runs and automations verify their saved worker identity and restricted tool catalog before contacting a model. A pinned assignment can outlive the process. An incompatible assignment is unavailable until resolved. Other workers remain inspectable.
- The host supplies its local date, time and UTC offset when an automation starts. A delayed run sees the time it actually started. The task text and webhook input stay separate from the host's time.
- When `hello.automation_revision` is true, a regular main window can use `automation:checked:run`, `automation:checked:update` and `automation:checked:remove` for an existing task without a webhook trigger. Send the task ID, a fresh `request_id` and the reviewed row's `definition_revision` as `expected_definition`. The host checks the saved task under the same lock it uses to admit the run or make the edit. On `automation_definition_changed`, reload the list and review the new task before acting. If a run receipt is missing, look it up with `automation:run:get` using the original request ID. Do not retry with an unchecked command.
- For a webhook with `webhook_text_editable: true`, use `automation:checked:update` with `id`, `request_id` and `expected_definition`. Only `name` and `prompt` can change. Omit all other fields, including the trigger. The revision covers the complete stored definition, including the hidden token. The host retains the trigger, token, model and enabled state.
- Request `automation:list` with `include_latest: true` to include `latest_results` when available. For each visible task with a completed run among the last 500 history records, this maps its ID to the latest `status` and `finished_at`. Reading the list does not reconcile jobs or return run output. Missing results can indicate unavailable history.
- If you customized `config/prompts/subagent.txt`, review the assignment when switching hosts. Python checks the profile template first, then the application template. The Rust host uses built-in instructions, the assigned task and context supplied by the parent. It does not apply the template override. Include any needed task-specific guidance in the assignment.
- The native host asks children to begin their final reply with `DONE`, `PARTIAL` or `FAILED`. A leading `FAILED` followed by a colon or whitespace and a nonempty explanation marks the child and its job as failed. The parent can still read the original reply and any separate outcome the child reported. Check both before considering a restart. A completed job can include a partial or untagged reply.
- Daily, weekday and weekly triggers use the host clock. A spring clock change shifts a missing time forward by the gap. A repeated time runs at its first occurrence only. The `skip` policy allows up to 60 seconds of delay. The `latest` policy catches up once for the most recent elapsed occurrence.
- Stored cron expressions use minute, hour, day of month, month and day of week. The optional sixth field sets seconds and the seventh sets the year. For example, `0 12 * * * 30` runs at 12:00:30 local time.
- For a webhook task, send a POST to the loopback host at `/hook/<token>`. Treat the per-task URL as private. Include an `Idempotency-Key` or `X-Request-ID` to identify one occurrence. Keys must be nonempty and at most 200 ASCII characters. Replacing a webhook trigger without a token preserves its URL. To rotate the token, explicitly set it to an empty string or supply a unique URL-safe token of 16 to 512 characters. The host admits up to 8,000 bytes of payload as untrusted input, with a 1 MiB request limit. The same key and admitted payload recover the same job across restart. A changed payload for that key is rejected. Without a key each request starts a new occurrence.
- When moving a stopped profile between hosts, leave queued child jobs with their original host. A host skips jobs owned by the other implementation during dispatch, cancellation and recovery. Returning to the original host can resume eligible work. Deleting a parent chat prevents either host from starting work for the retired chat.
- When you return to the Python host, a new child or an explicit restart gets its own checkpoint, even if the instructions are identical. To resume an interrupted child from an older profile, the saved run ID, task and scope must match. For a restarted child using the older checkpoint format, the saved outcome must also identify that generation. If the host cannot verify the match, inspect the child’s messages, outcome and tool receipts before starting more work. Earlier actions may already have taken effect.
- Inspect an owned child with `children:snapshot:get` and `children:detail:get`. A subscription follows the authorized chat and closes on navigation. Reconnect by requesting the current snapshot. When the host can verify the run, `native_receipts` in the detail response gives the recorded tool kinds, identifiers and outcomes for that child. Missing receipts leave the outcome unknown. A truncated list shows only the most recent entries.
- Development hosts can select absolute paths through `VARIANT1_EXECUTION_DB`, `VARIANT1_CODING_DB` and `VARIANT1_CODING_WORKTREE_ROOT`. Use separate databases for each profile. Packaged launches keep the installed path policy.

## Scheduled jobs and tool resolution

- The work scheduler runs registered artifact publication jobs. It checks cancellation and lease ownership before storing the result and final job state in one transaction. An existing job handle exposes `refresh()`, `wait()`, `events()` and `cancel()`. Use its returned handle’s `metadata["status"]` for the observed state. After publication, refresh the document before exporting a verified file.
- The tool registry resolves installed skills, plugin contributions and MCP servers for the calling chat. Extension subprocesses run local code. Use only trusted packages in the test profile. Search reads `config/tools.json` in that profile and is disabled without a configured provider. The local fixture tests use a scripted SearXNG endpoint. Model endpoint restrictions do not restrict network access by tools, browser pages, extensions or Python code.

## Worker controls and background work

The kernel in `chat:session:get` and `chat:runtime:get` describes the live
interpreter. Opening or refreshing a chat leaves a new kernel ledger free
of checkpoint signing material. For saved checkpoint, restore and capsule
details, request `kernel:continuity:get` for that chat.

For notebook controls, start with `kernel:inventory:get`. Send
`kernel:restart` with the displayed `chat_id`, positive `generation` and a fresh
`request_id`. For `kernel:interrupt`, also send the exact
`current_cell.execution_id` as `execution_id`. Check the operation and
`result.status` on the matching receipt. A busy or stale response leaves the
current execution alone. Refresh before deciding again.

When `hello.kernel_release_review` is true, the main window can request
`kernel:release:review` for its current idle chat. Send the displayed
`chat_id`, `generation`, `pid` and a fresh `request_id`. Review the notebook
and save any state you need before closing its Python process. To confirm or
decline, send `kernel:release:confirm` on the same connection within 30 seconds
with those three identifiers, the returned `review_id`, a new `request_id` and
an explicit `approved` boolean. Each review is single use. The host rechecks
the process, chat ownership, transcript, cell history and checkpoint policy
before closing. If the receipt is lost, refresh the inventory before acting.

At startup the host reads optional `action_surface.execution_limits.total` and `action_surface.execution_limits.per_chat` from the profile. Processes and terminals share these limits. Omitting a limit leaves it unrestricted. Zero blocks new starts in that scope. The model route controls tool concurrency per cell. The kernel settings `local_fanout` and `cloud_fanout` default to 1 and 8 respectively and the broker allows at most eight concurrent calls.

Child processes inherit a limited set of user, locale, display, terminal and system settings, including absolute directories on `PATH`. The host expands known directory variables such as `$HOME`, `$TMPDIR` and `$USERPROFILE` in project, working directory and file inputs. Other names stay literal. Use explicit project or process settings for additional variables. Process recipes can store these settings, so keep credentials out of them.

Commands, terminals and workers still run as your OS user. They can read files and shell startup settings that account can access. Check tracked background jobs separately before closing a chat or switching profiles.

Use `peers.list()` for peer handles and `peers.inbox()["messages"]` for message handles. Inspect a message with `message.inspect()`. Use a unique request ID for each send or reply. After a lost response, look up the original request with `peers.inspect_request(request_id=...)` before considering another delivery.

Read `tools:get` for the viewed chat. For a native catalog on the current release, the main window can explicitly confirm `chat:runtime:catalog:reset`. When `catalog.idle_reset_supported` is true, reset can keep an idle Python process alive and revoke its old tool handles. Otherwise, save any needed state and release the idle kernel first. A structural update with `chat:runtime:catalog:rebase` always requires a released kernel. After release, read `tools:get` again. Both commands require the chat ID, a fresh request ID and the exact source release, target release, mount revision and control generation from that read. A stale request leaves the catalog unchanged.

If every queued message is parked, a regular main window can review a required update or repair without removing those messages. Reset still needs an empty queue. Wait for the turn and worker to finish, pause the goal and release the kernel. Send `tools:get` with a fresh `request_id`, the current `chat_id` and `parked_queue` containing the queue `revision` and ordered `tickets`. Show the held message count and the effects of the proposed change. Only after confirmation, send `chat:runtime:catalog:rebase` with `confirmed: true`, a new request ID, the usual catalog fields, the exact `parked_review` and the reviewed `rebase_hint.reason` as `expected_rebase_reason`.

The review lasts 30 seconds and is valid once on the owning connection. A change to the session head, queue, goal, catalog or mutation authority requires a fresh review. A successful update leaves every message parked. Continuing a ticket requires a separate decision.

- Native mode reads `action_surface.kernel` in the profile configuration at startup. This includes concurrency, worker limits, timeouts, idle and absolute lifetimes, and checkpoint defaults. The host polls the existing session control record for operator changes to `stop_new_kernels` and `freeze_mutation`. A missing or unreadable previously observed record closes both gates.
- Inspect continuity with `session.continuity()`. A chat can opt in with `session.configure_continuity(checkpoint_enabled=True, restore_on_boot=True)`. Save a checkpoint before restarting if you need Python state restored. `session.checkpoint()` and `session.restart()` enqueue work. Waiting in the requesting cell returns a deferred receipt so the cell can finish. Inspect the job after the cell exits. The scheduler rechecks the current lease and retries only a busy response before the operation starts. A lost result never triggers an automatic repeat.
- Automatic restore requires the same CPython version down to the patch, operating system, architecture, runtime profile, tool catalog, environment and workspace. A source environment and a frozen worker can have different Python patch versions. If this check blocks a cell, the cell has not run. Keep the stopped profile copy and reopen it in the original environment to recover the saved variables. To continue with an empty notebook instead, open **Context → Python**, turn off automatic restore and submit the cell again. Chat history remains available. A later checkpoint can replace the saved one.
- Check the checkpoint’s exclusions before restarting. Save user-defined dataclasses as plain data if you need their fields later. The worker restores only its own reviewed `KernelRuntimeProfile` dataclass and never imports a class named by a saved record. Older checkpoints with other dataclasses fail before replacing the namespace. Arrow and pandas checkpoints use uncompressed IPC without extension types, with up to 4,096 batch messages and one million rows and field elements per value. The worker checks these limits before decoding batches.
- Restore and fork operations check ownership, workspace compatibility and generation. A fork also checks the source chat. Mutation starts disabled. The UI must send an explicit idle-chat change with the current revision. A missing snapshot store with outstanding checkpoint references blocks enabling Mutation. Turning authoring off leaves installed tools available.
- Peer inbox reads and sends are scoped to the requesting chat. Receiving a note does not start a model turn. Scheduled and manual automations and child assignments use separate headless runtimes. Children inherit a pinned route and workspace, cannot spawn grandchildren and cannot interact with a desktop. Use a fresh explicit restart to rerun a child. Manual automation requests have durable receipts so a reconnect can check the job without another send.
- Extension installation and promotion validate the source before activation. The native scheduler owns `extension.package.native.v2` jobs. The desktop sees the existing package operation name. Let jobs finish before switching hosts because each scheduler processes its own package jobs.

## Interrupted work when changing hosts

If the previous Python host stopped after a complete chat answer was settled,
**Review reply → Finish saving** can save the original pair of messages.
It requires the same chat head, original input, complete reply, matching
receipts and a fresh review. It does not run the model or any tool again.
If the records disagree or a tool outcome is uncertain, keep both profiles
intact and inspect the receipts in the profile that recorded the work.

An interrupted model call or unfinished tool step remains with the previous
host. A request such as `continue` or `resume the previous task` in that chat
cannot start a replacement call. Stop the native host and
[compare the profiles](trials.md#return-to-the-previous-app) before returning to the
previous app. If you choose to submit different work in
the same chat, a newer saved reply supersedes recovery of the older run there.
