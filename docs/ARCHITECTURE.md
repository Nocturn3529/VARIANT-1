# Architecture

## Desktop and host ownership

The [desktop](../rust/desktop) renders the interface and starts the matching
[Rust host](../rust/host). The [host driver](../rust/host/src/native/driver.rs) runs the model loop.
The [runtime](../rust/runtime) dispatches tools and supervises workers. The desktop connects to
the host over authenticated IPv4 loopback. It checks the launch record,
instance, runtime and trial status. A detached window connects to that host
with a chat-scoped view.

Only one host may write a profile. See [launch selection](host/startup.md#choose-the-host)
and [migration and rollback](NATIVE_MIGRATION.md) for the differences
between an ordinary launch, a trial and an offline inspection.

The native app uses a separate profile by default. To inspect existing data,
stop the original writer, [verify a copy](host/trials.md#check-a-copy-before-a-trial)
and open it with background jobs paused. An explicit turn can still have
external effects. After shutdown, [compare the saved history and receipts](host/trials.md#compare-chat-history-after-a-trial)
before deciding which profile to keep.

## One model-facing execution path

Models use the historical `ipython(category, code)` action. Despite the name,
it runs a custom CPython REPL with top-level await, not Jupyter or IPython.

```text
model -> Python cell -> mounted proxy -> capability broker -> canonical service
```

ASTB exposes capabilities progressively, as they are needed. Python can hold
data, compose calls, create helpers, and transform intermediate results. The
Rust service responsible for a resource remains its authoritative owner.
New integrations should extend this path rather than introduce competing tool
loops or state controllers.

The in-process file tools use the same mounted proxy path. `grep` supports
explicit literal and regex modes, including a distinct error for invalid regex.
Search skips special files and verifies the opened descriptor before reading.
The default search limit is 2,000,000 bytes per file. An exact file search can
request a higher limit up to 64 MiB. Search results identify incomplete coverage.
An `apply_patch` replacement can require an expected match count before the
ordered batch changes any files.
Replacements preserve the file's existing UTF-8 bytes outside the edit and
retain POSIX mode bits. The rollback journal identifies the actual publication
for each path. Recovery reverts a replacement only while its identity and bytes
match the recorded publication. It retains older interrupted journals without
publication evidence for review.

The Rust desktop receives host events and submits explicit user decisions.
The host checks the connection, chat, window and reviewed operation before
applying a change. The [desktop guide](NATIVE_DESKTOP.md) describes the
controls and platform-specific capabilities.

Desktop control uses the pinned cua-driver. The Rust
[desktop control crate](../rust/desktop-control) owns the driver session.
Tool responses are scoped to the initiating request. When the outcome of an
input is unknown the client must inspect the target before retrying. Driver
checks in `scripts/driver` are independent test clients. The macOS build
includes the vendor-signed driver and checks the bundle before use.

Guided setup sends `mode:set` with `scope: "default"`, a `request_id`, and
the selected cloud provider and model. The host validates the configured
provider and the new-chat support rules, then saves mode, provider and model
in one write. The matching `mode:ack` reports `applied` with the saved route
or `rejected` with a code and message. After a disconnect, `config:get`
returns the current `mode`, `provider` and `cloud_model`. Applying a choice to
the open chat is a separate `scope: "session"` request with its own
`session:settings:ack`. Local model loading still goes through the local picker.

The composer picker searches by model and provider. Use the arrow keys to
move through results and Enter to select one. Favorites and Recent are stored
on the device. Picking a model normally changes only the open chat. To change
the default, choose **Change** beside **New chats** and then choose a model.
The picker offers the configured local model here only when it is usable.

`model:options` returns `current`, `default`, `default_source` and `local_model`.
When Local is selected without a usable runtime and model, the first chat in
an empty store and newly requested chats can use a connected cloud model.
The resolver checks the preferred provider, configured fallback chain, linked
accounts and remaining providers against the support matrix. An unavailable
selected subscription cannot promote an unrelated paid key. ChatGPT plan
choices require a per-chat selection bound to the verified account and its
current model list. For eligible automatic defaults the picker marks this
selection **Auto**. Resolving it neither writes preferences nor sends a prompt.
Reopening or sending in an existing chat does not run this fallback.

**Effort** lists levels available for the exact provider and model.
**Reasoning** offers a switch where the provider exposes only on and off.
Models that manage their own reasoning have no manual control. ChatGPT
offers the reasoning levels returned for the selected account and model.
An effort change checks both chat ownership and the current account binding.
A local table covers older connections and key-based providers.
The [OpenCode Go catalog](https://models.dev/experimental/v2.0/providers/opencode-go.json)
and [Zen catalog](https://models.dev/experimental/v2.0/providers/opencode.json)
can differ for the same ID. The
[OpenRouter catalog](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens)
distinguishes omitted effort choices from a null list, which allows all
gateway levels. Mandatory reasoning removes the option to disable it.
Only the local adapter determines which fields are sent.

Provider configuration and live connection evidence are separate. Settings checks
refresh native OAuth when needed and verify model listings; recent checks expire
after five minutes. Ollama's local helper and cloud tags do not prove cloud account
access. Individual model availability still depends on inference requests.
Nous Portal uses Hermes's fixed loopback inference proxy. Settings starts its
device authorization inside Hermes's installed Python environment, forwarding only
the verification link, user code and completion receipt. Hermes owns token storage
and refresh. The helper waits for an owned commit acknowledgment before replacing
credentials and uses the shared process-tree owner for cancellation. Explicit
sign-out operates on the shared Hermes account; VARIANT-1 leaves credential
storage to Hermes. The proxy catalog supplies context windows, supported
reasoning controls and defaults for each exact model ID. The picker and the
outgoing request use the same effective reasoning rule, with explicit profile
rules taking precedence. Saved models that leave the catalog appear unavailable.
The pinned action surface still requires a support-matrix rule that matches
the route.

On the Nous LongCat 2.5 Free Chat Completions routes, an oversized Python
call that the runtime rejects before execution has a compact representation
in later model requests. The saved run keeps the original arguments and
correlated error. Provider replay that requires exact call arguments keeps them.

The Rust catalog determines the capabilities available to each chat.
The worker exposes the selected contracts through Python proxies.

Cross-category discovery indexes method names as well as capability roots.
An exact method search returns its owning root, category selection and up to
three matching call signatures without changing the mount. Local
`toolbelt.describe('object.method')` reads that pinned contract; unknown calls
on a mounted object list its actual methods and the documentation entry point.
A mount that displaces a user variable restores that binding on unmount.
`toolbelt.describe` accepts both `tools.read_file` and `read_file`. A successful
mount reports whether the worker has installed the new contracts. Inspect that
status before using a new method in the same cell.

The Rust runtime owns worker generations, deadlines and checkpoint
decisions. The [kernel supervisor](../rust/kernel-supervisor) manages
processes and framed REPL transport. A successful write only proves
delivery to the input pipe. Only a terminal result establishes the outcome
of a cell. Losing a receipt does not authorize an automatic replay.

The host handles admission, scope, generation, cancellation, tool dispatch
and receipts. The CPython worker carries the [capability proxies](../worker/kernel_runtime/worker_bridge.py).
The host links its file reader and process helpers directly into Rust.
For `read_file` it opens a source once, reads in chunks and checks the file
identity before and after scanning. The reader preserves UTF-8 replacement,
line endings and whole-line limits and hashes both raw and decoded content.

## State lifetimes

**Live state is not the same as saved history or restart recovery.** Variables,
imports, and helper functions survive calls within one live Python generation.
A reset, restart, eviction, or process failure can end that generation.

Persistent kernels have no default cell deadline, resource quota, or automatic
retirement based on idle time, age, or the number of live chats. Process-tree
ownership and explicit shutdown still apply. Positive host overrides can enable
quotas or retirement; disposable mutation workers have their own bounded policy.
Resource status reports a disabled memory quota and its pressure ratio as `null`,
while retaining available usage measurements. A configured quota with an unknown
usage measurement also has an unknown pressure ratio.

The Cache footer opens the focused chat’s prompt cache and Python kernel status.
Its Manage kernels dialog lists live kernels, queued cells, CPU, and memory,
inventories retained sessions, and distinguishes live
interpreter measurements from earlier worker snapshots. Tree RSS is a sum of
owned processes and can count shared pages more than once. Releasing a session
is explicit, generation-fenced, and refused while a run is admitted, including
between cells. Optional checkpoint policy applies to operator release; default
checkpointing and retirement behavior is unchanged.

Portable checkpoints preserve supported values and report exclusions. They do
not capture arbitrary clients, connections, threads, or live handles. Portable
checkpointing and restoration are optional and disabled by default. New
checkpoints preserve dictionary order and nested sharing for supported Python
containers. Older checkpoint formats remain readable. An operator restart
requires a durable, readable recovery reference if a checkpoint is requested.
The most recent attempt and the last recoverable checkpoint are tracked
separately.

`session.restart()` and `session.checkpoint()` enqueue work for the admitting
generation. Waiting in that same cell returns a deferred result. Finish the
cell and check the job later. An obsolete request is superseded without
touching its replacement worker or changing its recovery state.

Chat history, model continuation records, artifacts, reusable
tool source, and live Python objects have different persistence contracts.

A chat has at most one goal (`chat_goals`, one `chat_goal` table in the work
database): an objective, a status (active, paused, blocked, budget_limited,
usage_limited, complete), an optional token budget, tokens used and active time.
`/goal` saves the goal and starts its first turn with the objective as the user
row. Whenever the chat goes idle while its goal is active, the idle listener
admits one more goal turn through ordinary chat admission; queued input,
settings changes and running turns always go first. Each goal turn's input is a
continuation prompt carrying the objective as data, the budget, and the rules
for progress, verified waits, a requirement-by-requirement completion audit and
when to report blocked. History shows the objective, or a short "continue"
marker, with `origin: {kind: "goal"}`; the assistant row of the turn that
completes the goal carries `goal_event`.

The owning chat's model reads and sets the goal with `session.get_goal`,
`create_goal` on explicit user request, and `update_goal` to mark it complete,
blocked, or paused at the user's request. The composer offers pause, resume,
edit, clear, and confirmed replacement. Stop cancels the turn and reports the
goal pause separately. A failed durable pause suppresses local continuation
until the pause succeeds or the user explicitly resumes. When the host starts, it pauses any goals still recorded as active.
Each turn binds to the goal it can act on. A provider request carries
its goal identity from dispatch through settlement, including requests made
by children with inherited scope. The goal's counter adds uncached input and
output tokens, with cumulative usage applied once per request independently
of the usage ledger. Reaching the budget marks the goal `budget_limited` and
gives the running turn a wrap-up note before its next call. Automatic
continuations end at that boundary. Three empty automatic turns or three turns
of failed execution block a goal. A turn-ending error blocks it, and a provider
quota error marks it `usage_limited`. Resources keep their chat and tool
lifetimes. [Startup recovery](../rust/runtime/src/goals/storage.rs) clears
prior activations and keeps accumulated charges. Review the last turn before
explicitly resuming. Closing a window grants no background permission.

### Extension and worker boundaries

Use the narrowest operation that fits the task. A
[versioned project search](host/sessions.md#search-the-current-project)
offers a bounded read with a declared input type, advertised capability,
connection owner and explicit result. Old clients continue using their own
methods. A missing capability never authorizes a broader fallback.

The [Rust broker](../rust/runtime/src/broker.rs) validates individual tool
calls and their scope. Short scripts can compose brokered calls, but limiting
calls or execution time does not isolate a Python script's own file or network
access. The [worker launch policy](../rust/runtime/src/kernel/worker.rs)
limits inherited environment variables. CPython still runs as the local user.
Use a separate OS account or an external sandbox for untrusted workloads.
A repository file is data until reviewed. Opening a project does not grant
its instructions permission to run tools.

## Provider accounting and capacity

Provider model listing retains exact-ID context-window metadata for the current
router lifetime. Explicit `cloud.context_windows` or provider overrides take
precedence. A paid catalog entry does not qualify an unlisted free alias;
unknown routes retain the conservative projection budget and an unknown public
window. The composer separates context window, reply reserve and input headroom.
Provider-reported cost, including zero, takes precedence over catalog estimates
through telemetry, request manifests and durable usage accounting. Estimates
remain distinct from billed cost; absent cost remains unknown.

The composer measures the input to the latest model request in the selected
chat and route. During a turn that input can include interim Python calls,
their results and images. An ordinary next turn starts with the saved conversation
and fresh instructions. Earlier cell results stay available through
`session.context()`. The measured input can therefore fall sharply between turns
even when every user message and reply is still present. If there is no matching
request receipt, the host labels the projected conversation as an estimate.

Some providers send the same display text as both reasoning and a summary.
The first channel streams immediately. The host waits to show a matching
second channel until the text diverges or the call ends with two different
texts. Each retry and each model call keeps its own identity. Reopening an
older chat pairs identical completed rows from opposite channels within the
same model segment. This display step leaves the stored conversation intact.

Snapshot Resume retains the graph identity, while newly claimed inputs,
delivery receipts and native settlements use the current admission's run ID.
Active-input display reads snapshot owner identity under the registry lock,
read bounded ticket metadata outside it, then recheck that identity before
publication.

Native peer requests default to `steer`: a busy recipient consumes them at a safe
step, while an idle or ended session starts its own normal admitted turn without
requiring an open chat view. Explicit `follow_up` waits for idle. Busy wake tasks
wait for an idle event. Notices and results do not start unsolicited turns.
`peers.self()` identifies the caller; incoming request framing also names the
recipient. Request-handle inspection/waits expose a committed native answer and
terminal status by exact recipient run/admission identity. This observation
creates no synthetic reply or prompt and is not independent task verification.
Explicit replies remain supported and take precedence in message waits.
Startup reconciles consumed native requests that have exact admission/run proof
but no settlement into explicit uncertain observations, without replaying work. Process-owned finalization remains
protected even after admission release; legacy requests without proof are not
assigned invented identities or outcomes.

The metadata-only `data/model-usage.sqlite3` ledger retains physical requests
independently of the bounded model inspector. It records session/Goal/run lineage,
provider/model, retries, available token fields and their reported coverage,
generation identifiers and terminal outcomes. Incremental rollups retain totals
per session, Goal, model and UTC day without rescanning request history on each
turn. Reasoning counters are not added again to provider totals. Missing counters
remain null; superseded attempt durations remain unknown. OpenAI-compatible streams
retain observed identity and reported partial usage before interruption. Observation
failures remain visible and do not fail inference.
Optional observer reconciliation reads OpenRouter generation usage metadata for
already recorded generation IDs. It retains native-token counters and reported
costs, excludes normalized router counts with different token units, and never
requests stored generation content.

The former fact/profile memory store, automatic recall, extraction, proposals,
approvals, and consolidation have been retired. Startup removes only those
memory tables from the shared ASTB database. `/remember` reports that fact saving
is retired.
Saving a conversation does not imply that its live Python objects can be restored.

Agents retrieve earlier evidence explicitly through the always-mounted
`session.context()` method, including when mutation is off. It returns a retained
view handle with `status()`, `read()`, `search(query=...)`,
`expand(source_id=...)`, and `refresh()`. This adds no provider tool or ASTB slot.
Hidden child/automation runtimes can read their own retained runtime evidence
without a canonical conversation. A parent explicitly requests an owned child
with `session.context(child_id=...)`; ownership is checked on capture and reuse,
and deletion invalidates its views. Missing canonical history is reported.
Views capture committed canonical ancestry, a cell-ledger upper sequence, and
retained native snapshot cursors. Canonical ordering follows graph edges; cells
follow ledger sequence. These owners do not form one atomic global chronology.
Search covers canonical text and retained cell source/result text; native
snapshot search covers metadata. Expansion loads the scoped source and verifies
its integrity. Native expansion projects visible messages and calls, excluding
opaque provider reasoning. Snapshots can repeat history and are not additional
actions. Pages and text expansion expose continuation cursors and coverage.
Search match offsets address the indexed text projection; structured JSON and
native snapshot expansion can have different offsets. Expansion continuation
offsets always address the returned source text.
Cell expansion accepts `part='source'` for code, `'result'` for the result JSON,
`'output'` for event evidence and `'text'` for the decoded, retained output.
The default expansion page is 8,000 Unicode characters. For longer sources,
pass `next_offset` as `offset`. For read and search pages, pass `next_cursor`
as either `after` or `cursor`.

The model sees at most 10,000 characters from a successful Python cell. If
that preview omits a range, it includes the committed cell ID and the missing
range in the stored text. The agent can read it with
`session.context().expand(source_id=source_id, part='text', offset=start)`.
Category and workspace notices are outside those offsets. Reading the result
does not execute the cell again. Worker and kernel limits still apply before
storage, and event evidence records any earlier omissions and artifact references.

Catalog contract changes, such as the base/children methods, do not rewrite
pinned chats: they keep the explicit structural-rebase requirement, which needs
an idle runtime and fences its Python generation. Existing session tools follow
that rebase contract rather than being silently overwritten at startup.

The session-context SQLite index is derived data, not a new transcript owner.
Immutable source descriptors and text are shared across frozen views. Views
retain stream-prefix bounds; ordinary capture indexes committed additions rather
than rereading the archive. Canonical divergence uses a paged ancestry rebuild
with shared records. Native snapshots have a stable source-owned commit ordinal
and deletion epoch, independent of SQLite rowid reuse or VACUUM. A view does not
copy every native thread boundary. These are storage-order cursors, not proof of
one causal timeline across source owners.

Literal search uses a case-folded FTS5 trigram candidate index followed by exact
verification. A bounded selectivity probe chooses candidate lookups for rare
matches and ordered membership pages for common matches. Short queries and
SQLite builds without the tokenizer use an explicit scan fallback. Text identity
is stable across VACUUM; equal text does not collapse distinct recorded actions.
Read pages and exports use keysets, without a full archive in Python memory.
Disk storage still grows with retained evidence and view metadata; no age policy
silently deletes historical sources. Individual native checkpoints retain their
existing bounded whole-payload codec.

Views survive host restart, remain frozen until explicit refresh, and cannot be
read from another or deleted chat. Historical content is evidence rather than
new instructions or permission to replay effects. Active user instructions,
runtime contracts, and the existing working-context compactor remain. A future
cross-session source pool is a separate design; no fact extraction or automatic
history lookup is required by this reader.
`session.context(view_id=...)` reopens a saved view identity after a kernel or
host restart with the same ownership checks.

The Session context Settings page is a user control-plane browser over an
explicitly selected conversation and saved view. Its correlated requests use
the same scoped reader; agent retrieval remains limited to its session and
explicitly owned children. Capture and refresh are explicit. Native export
selects a destination, streams JSONL or Markdown to a staging file, verifies
source integrity and scope, then publishes atomically. Receipts include byte
count, SHA-256, source count and omissions. Binary artifact references remain
references rather than embedded payloads. A failed or cancelled export cleans
staging and preserves an existing destination. Existing files require explicit
overwrite authorization; export creates no model call.

Canonical ancestry queries drive the recursive frontier before looking up each
parent edge, so SQLite does not scan every conversation edge at each recursion
step.

Kernel storage ownership is acquired before scratch cleanup or interrupted-cell
reconciliation. Lifetime OS locks cover the canonical scratch and ledger paths;
PID creation identity supplies additional owner evidence. A competing live owner
blocks startup. Unknown legacy ownership is preserved with diagnostics. Recovery
records uncertain effects and never re-executes a cell to reconstruct evidence.
Portable capture keeps bounded byte/hash checks and validates new encodings in
a second traversal; reused values need one traversal. Capture does not skip a
checkpoint merely because a cell succeeded.

`children.wait(targets=..., timeout_s=0, after_cursor=...)` observes a bounded
set on the existing children object. Zero timeout takes a snapshot; a positive
timeout, at most 30 seconds, waits for the first committed terminal or attention
state under one shared budget. Cursors suppress repeated outcome delivery,
partial rosters are explicit, and full reports remain on child handles. A timeout
does not cancel children. Parent Stop retains descendant ownership; no paid idle
parent wake or model polling is needed for status updates.

Native child results carry execution status, terminal reason and error separately
from their text and self-reported objective outcome. Output-limit failures retain
partial reports and the native run identity; inspection and the Agent team detail
show those diagnostics. A restart clears the prior generation's terminal reason.
Only a running child sees `session.report_outcome` in its prompt, tool search and
Python namespace. The child service verifies the native run on each report.

Agent command/process modes use noninteractive editor, pager, Git prompt, and
color defaults; explicit environment settings override them. Interactive
terminal profiles keep their existing behavior. Windows PowerShell and
taskkill helpers resolve from absolute system paths, avoiding project-directory
lookup. This adds no dirty-worktree guard or destructive Git command policy.

Managed process readiness refers to a running attempt. Health observations are
applied only to the attempt that was checked. Scheduled automations start their
first eligible window at creation or when the trigger changes. An already
accepted occurrence retains its original settings. Invalid schedules are
reported in the list and skipped independently during scheduling.

For a manual run, send `automation:run` with an automation ID and a unique
`request_id`. The matching `automation:accepted` response carries the durable
job ID and status. After a disconnect, `automation:run:get` with the original
IDs queries that admission without starting work. An unknown result requires
reconciliation. Worker completion is saved separately from history, notification
and scheduler completion. A retry can publish a pending result. If notification
delivery is uncertain, the job ends as `unknown_effect`.

The desktop peer list accepts a query and offset, filtering before the page
limit. `peers:inbox` retains its ascending `after` cursor for existing callers.
Use `newest: true` for descending results, then pass `next_before` as the
exclusive `before` cursor when `has_more` is true.

Stream framing uses consumed/search cursors and amortized buffer compaction.
Valid UTF-8 is clipped at complete characters with byte accounting. Bounded
diagnostics and degraded broker results expose omissions. MCP inventories have
page, item, and elapsed limits; a failed refresh preserves the last good catalog
rather than publishing a partial replacement. A refresh commits only while its
original connection still owns the catalog.

Messaging recovery checks the stored incoming envelope against the current
allowlist and prefix, then routes the normalized prompt saved at admission.
Telegram and Discord checkpoint each confirmed reply chunk so a retry resumes
after the durable delivery cursor. Automatic senders recheck the next retry time
after acquiring the ticket lock, including when a previous send just failed.
An interrupted route with uncertain effects
can recover a committed response by ticket. Without that evidence the gateway
keeps the message in reconciliation. A configuration read failure blocks writes
until a successful reload.

Compaction labels matched tool outcomes with names and failure state. Its
file-state section has a character budget, retains modified paths before reads,
and reports omissions. Oversized complete metadata is retained in a scoped
artifact for later recovery. An edit-call path alone does not prove a successful
change. The existing protected tail supplies recent assistant context, so no
extra assistant anchor is injected.
An internal recap starts with a 1,900-token output budget. A confirmed length
stop enlarges a later scheduled retry to at most 7,600 tokens, under the existing
backoff and per-projection attempt limits. Success resets that budget. Recap
section/sentinel validation and native tool lineage remain required; rejected
summaries retain the full canonical history and do not change the selected route.

Provider recovery stays inside the canonical router. The optional
`provider_recovery` configuration defaults to disabled and names explicit
`fallback_routes` plus `auxiliary_routes` for `internal_json`, `internal_prose`,
and `vision`. Routes name mode/provider/model; each chain contains at most four
entries. `max_attempts` bounds physical attempts across credential alternatives,
retries and candidates (default 4, configurable 1–12). `max_wait_seconds` bounds
retry backoff waits (default 60, configurable 0–600); existing wire timeouts still
apply. No alternate route is discovered or activated without configuration.

Structured errors distinguish quota, rate, authentication, transient, context,
modality, request, and content-policy failures. Refusals are terminal. Cooldowns
honor reported reset times and credential identity; ordinary same-account token
refresh does not reset a quota cooldown. Cooldowns live in process memory and
create no timer-driven model calls. Main fallback promotion belongs to the run;
auxiliary routes belong to their individual calls. Process-wide selection stays
with the user. Cross-route requests use portable copied messages, preserve exact
tool-call/result relationships, and omit provider-owned opaque replay. Published
output/tool calls and completed effects fence retry and fallback.

Native checkpoints retain the selected/effective route and hashed wire identity.
Resume restores an effective fallback only when current configuration and wire
identity still permit it; otherwise outbound copies use portable history. The
stored checkpoint remains intact and pending tool ownership remains unchanged.
Qualification requests explicitly disable both the new policy and the existing
unbound provider fallback chain, so a backup cannot qualify as the requested
primary.

Provider routing Settings expose the ordered main chain, named auxiliary chains,
optional route effort and attempt/backoff limits. Saves validate declared effort
values and known providers, fence stale drafts with a policy revision, and report
success only after durable configuration saving. Failed saves restore the prior
policy. Route availability and request capability/context admission remain
runtime checks; a saved configuration is not a model qualification result.
An explicitly chosen auxiliary effort overrides that profile's lightweight
reasoning default for the selected call. Without that choice, existing internal
profile defaults remain. Auxiliary calls never promote the main run's route.

The activity trace is a bounded display projection, not a complete output log.
Live and saved ordinary traces keep the newest 48 events and record earlier
omissions; provider summaries retain their separate storage bound. Tool failure,
interruption, timeout, skipped/degraded work, and unknown outcomes remain distinct.
Managed credentials and recognized secret patterns are sanitized before display
clipping, activity broadcast, and annotation persistence. Execution inputs and
internal outcome records keep their existing contracts; cloud-envelope secret
egress remains a separate firewall.

Client trace enrichment is written after the run's durable assistant commit.
An explicit commit confirmation starts delivery even if the later append event
is lost; legacy completion frames wait for the durable append. Session/run/request
acknowledgments confirm that separate write. Unconfirmed
activity saves have bounded retries and reconnect reconciliation; the frontend
does not claim that an unconfirmed trace is saved merely because its reply is.
Disclosure state is chat/run/call scoped. These identities carry expanded rows
from live activity into settled and reopened turns. An admitted peer reply wait
updates the active Python row for the duration of the wait. Shared elapsed timing
and selected store subscriptions avoid unrelated control updates during token
streaming.
Idle projection eviction and confirmed deletion coordinate context, receipt,
disclosure, and turn data without retiring a Python generation. Active work,
drafts, pending input/preparation, and unfinished settings or annotation requests
are protected, including unconfirmed trace evidence; settled admission fences
survive idle view eviction.

WebSocket requests and browser acknowledgements carry their originating
session. Only the owner can authorize a change. Losing the connection
invalidates in-flight approvals.

Admitted Goal and peer turns project into their owning chat's live transcript.
Their original source remains in the event; the UI chat lane requires explicit
session and admission identities. Start frames also carry the matching run
identity. Fresh admissions may change ingress clients, while stale admissions
and separate voice/subagent streams remain excluded.
Active-input projections contain the genuine admitted root and the latest 64
delivered tickets under the exact run/admission identity. They are display
observations, not transcript writes or queue resumptions. Queue snapshots keep
their revision fence independently of delivery receipts. Delivered user inputs
split live activity at their delivery timestamps, with a stable admission key;
the correlated durable append replaces their temporary rows exactly once.

The chat timeline retains per-call narration beside public summaries, tools and
peer messages. Consecutive tools fold into a run. Mid-run snapshots carry exact
admission identity, structural revision and model segment. Equal revisions may
contain a longer live-text buffer; recovery keeps newer/later observed text,
rejects stale admission/revision snapshots and prevents text regressing to an
earlier segment. Completed narration clears its live buffer. Recovered terminal
tool traces use the same run-correlated annotation retries as ordinary completion.
Peer rows render synchronously; the Review panel loads on demand with a visible
loading state within the existing startup bundle budget.
Bounded run snapshots include a cumulative omission watermark. The Deck merges
it with its smaller display window without counting the same prefix again on
refresh. Older retained evidence opens through the paged Session context view;
the activity preview and DOM remain bounded.

Physical-request accounting retains SQLite WAL with FULL durability. Repeated
provider identity chunks are coalesced per manifest in a bounded cache. Patches
use a bounded serial writer off the event loop; terminal request boundaries await
an ordered write fence, independent of future requests from other sessions.
Pending partial-usage writes coalesce to one per request. Lost request or usage
writes are counted in `usage_ledger_failures`; chat goals count their own tokens.
Explicit provider cost, including a reported zero, survives normalization;
missing cost remains unknown. OpenAI-compatible streams retain allowlisted
end-state, terminal-marker and parser-count diagnostics per physical request,
without retaining frame text. An incomplete stream does not publish buffered
tool calls or manufacture usage. Individual SSE frames have a bounded size.

OpenCode Zen and Go are API-key routes with explicit model selection. Their
profiles resolve model-specific Chat Completions, Messages, Responses or Gemini
transports before admission and dispatch. Zen and Go may route the same model
name differently. Requests carry VARIANT-1's own client identity and its opaque
durable-chat key in `x-opencode-session`, including auxiliary calls. Public
catalog access alone does not confirm the key’s quota or model access.
See [direct subscription access](host/providers.md#direct-subscription-access)
for the ChatGPT authorization and inference contract and legacy removal.

The desktop requests a graceful stop and waits for its host. The host
monitors its desktop owner independently of the socket, drains turns and
stops owned processes during shutdown. See
[closing the app](desktop/start.md#closing-the-app) for tray behavior.

Lost navigation acknowledgements keep the composer fenced until a correlated
retry, another selection, or a rebind to the visible chat succeeds. Active chat
projections reconcile every five seconds using at most one outstanding read per
chat. Those reads address only retained call IDs through the durable dispatch
index, and carry observed admission/run identities; a late response cannot
settle a newer admission. Terminal receipts also settle missed completion frames.
An immutable `astb_run_settlement` row retains each exact admission's receipt
separately from conversation append status and recoverable checkpoints. Indexed
lookup repairs missed terminal status; cursor reads are bounded to 200 rows.
Its answer preview is bounded to 16,000 characters with an explicit truncation
flag. Older runs without a settlement are not inferred successful or backfilled.
Missing individual tool results remain interrupted/unobserved until exact evidence
arrives. Final tool aggregates read durable dispatch/result records, so failed
turns retain counts beyond the bounded live trace and do not count replayed call
IDs as new dispatches.

[Git Review](desktop/workspace.md#review-local-git-changes) reads local
repository state and commit history. It resolves branch tips before
requesting a diff and uses a merge base for the branch comparison. A
selected commit shows its first-parent patch. Refreshing the panel does
not stage or discard an edit.

### Chat ownership and browser handles

Files, Review, Terminal and browser panels follow their owning chat.
The Rust host distinguishes an embedded page from a separate managed
Chromium session. Browser selection, user approvals and download handling
depend on the platform. See the [Windows and Linux](desktop/browser.md#choose-a-browser-on-windows-or-linux)
and [macOS](desktop/browser.md#choose-a-browser-on-macos) controls.
A model turn can release its own temporary tabs without interrupting an
unrelated user download or closing a user-owned popup.

Use `browser.read(tab_id=...)` for an exact tab mentioned by the user. The
Deck ID in `page.tab_id` can differ from the backend handle's `page.id`.
The lookup checks the owning chat's live inventory. Missing or ambiguous
targets fail without opening a replacement or changing the browser selection.
For built-in tabs, `result.session.pages()['active']` is the owning chat's
selected page, or `None` when unclear. Inspect `page.shown` on fresh inventory
for visibility. `page.kept` describes retention. A tab retained as `shown`
can subsequently be hidden. `opened_by` and the optional `opened_run_id`
describe provenance. A later run in the same chat may use a retained tab.

Browser observations are snapshots. `result.page.text` refers to the same
captured text as `result.text`. If the observed page was bound to the agent,
`result.session.current` returns that page without another host call.
Use `result.session.pages()['current']` for the agent's latest bound page and
`page.observe()` for fresh text and controls. Read, navigate and screenshot
accept a page handle or its string ID. An element supplied to
`page.fill(element, text)` must belong to that tab and its current document.
The embedded host verifies the resulting field value across two samples
after editing. A refusal before input is a failed operation. An edit that
cannot be confirmed retains an uncertain outcome and must be inspected
before any retry. Filling a field does not submit it.

`page.wait(selector=css, timeout_ms=5000)` returns when the element is
visible. Other supported states include `attached`, `detached` and `hidden`.
Choose a condition that distinguishes a new response from an existing one.
The embedded host runs a bare `page.evaluate(expression)` as supplied.
With `arg`, it calls the supplied function once with one JSON value,
including an explicit `None` passed as JavaScript `null`.

Browser readiness describes whether a chat can reach its browser. A confirmed
tab is `ready` even at `about:blank` or before the host reports its URL.
An empty inventory is `idle`. Startup can report `connecting`, and a failed
inventory check reports `connection_failed`. A status check never opens or
selects a tab. It preserves a sign-in prompt observed on the current document.
An unchanged result still answers the requesting client without a second
write or broadcast. Passive checks leave the selection revision unchanged.
Default adoption uses the observed selection revision, including older
state-only rows.

## Managed local models

The model picker and library read the same inventory. A managed download is
identified by its repository, revision and exact manifest paths, including
split weights and the selected projector. An additional GGUF in the directory
is an unmanaged file. Deletion checks for unexpected entries before and after
withdrawal, and removes only listed files and their empty directories.
The picker uses the same action surface and model support matrix as activation.

## Mutation

Mutation means changing executable tool methods, not training model weights.
Authoring is off for new chats. When enabled, a model can register its own
Python helper as a chat-local tool (`toolbelt.synthesize`) or replace a mounted
callable, for example one that just failed (`toolbelt.mutate`). Registration
checks the source's syntax and `run(arguments)` contract, and that the tool's
alias and parameter names can be mounted in Python; example cases are
optional and their outcomes are only reported. A registered tool stays until the
model or user revises it, rolls it back, or resets it: failed calls are recorded
but never remove it, and there is no lifetime limit on attempts. Older inactive
versions lose rollback eligibility. Their provenance remains available, and
each object revision stores the effective source references for its methods.
The resolver can inherit an unchanged method without walking the entire history.
A saved proxy or failure targets the revision it originally observed. Revising
a newer target requires a fresh reference. A failed first invocation identifies
the newly activated callable and its arguments for repair.

Each call runs in a fresh worker that does
not share the chat's live namespace; registrations persist across kernel restarts.
Turning authoring off does not silently remove an already-active tool overlay.

Disposable mutation workers retain process-tree ownership until all descendants
have exited, before deleting their workspace. Retirement is protected against
repeated cancellation and has a separate bounded cleanup allowance. Candidate
errors remain candidate errors when cleanup also fails; cleanup failures have
their own diagnostic category. Windows persistent and mutation workers start
suspended, enter their Job Object, and then resume. This also owns the real
interpreter created by a venv launcher; a Python-level gate alone cannot prevent
that earlier launcher fork.

## Authority and intervention

Cancelling kernel boot retires the partially started lease before propagating
the caller's original cancellation. Repeated cancellation cannot interrupt that
cleanup, and cancellation is not converted into a retryable startup failure.
The manager still retries genuine boot failures; a later explicit request can
start a new generation after cancellation.

The runtime operates with the current user's permissions; it is not a security
sandbox. ASTB controls capability discovery, not ordinary Python's underlying
authority. A selected project directory is not a filesystem security boundary.
A running kernel keeps its launch directory when the chat's default project
changes. Relative host calls from that worker stay with the original project.
The model sees both paths and can use an absolute path or restart the kernel
to adopt the new default. An explicit workspace revision still starts a new
generation. A missing bound project rejects relative work.

A terminal startup key identifies the initial command and its first input
receipt. A repeated request returns that receipt. A different command with
the same key is rejected. Uncertain writes are never retried automatically.
One-shot command results report the launch directory and its relation to the
active project when known. An existing literal relative `cwd` takes precedence
over the project-name shorthand. Timeout errors identify the durable process
and its observed state. Printed process listings include the handle's stable ID.
Terminal resize receipts carry the previous, requested,
and effective sizes. The resize event records both the old and new geometry.

Stop, Steer, active cells, background Python work, and durably admitted jobs have
distinct lifecycles. Cancellation may require terminating a blocked worker and
cannot reverse an external effect that has already completed. Integration
receipts should report uncertainty rather than imply success or rollback that
has not been established.

An interrupted cell can retain its generation and ordinary background Python
tasks when interruption completes cooperatively. Terminal Stop can close the
generation if work does not settle; closing or restarting the kernel ends its
live state. Ordinary chat steering waits for the current cell to complete.

## Development ownership

Keep application state in the host and render it through the desktop's
typed events. Keep Python additions inside the documented worker contract
or an isolated test or build tool. When that contract changes, update
`worker/worker_sources.txt` as needed, rebuild both host and frozen worker,
and repeat the [relocation checks](NATIVE_WORKER.md#check-a-relocated-build).

## Two Rust workspaces

The host and the desktop ship together. Keeping their Cargo workspaces separate
lets a host build run without compiling the windowing, graphics and embedded
browser dependencies. Both use [workbench-files](../rust/workbench-files)
by path. Check a change to that crate in both workspaces.

### Find the crate that owns a change

| Area | Crate | Responsibility |
| --- | --- | --- |
| User interface | [desktop](../rust/desktop/) | Windows, panels, user input and rendering |
| Application state | [host](../rust/host/) | Sessions, storage, models, scheduling and approvals |
| Tool execution | [runtime](../rust/runtime/) | Tool calls, artifacts, managed browsing and execution state |
| Python sessions | [kernel-supervisor](../rust/kernel-supervisor/) | Worker lifetime, REPL protocol and the bridge to [CPython](../worker/README.md) |
| Child processes | [execution-hosts](../rust/execution-hosts/) | Pipes, terminals, process limits and cleanup |
| File reads | [host-services](../rust/host-services/) | Read file snapshots with bounded output |
| Shared platform rules | [workbench-files](../rust/workbench-files/) | Profile locations, activation and filesystem operations |
| Desktop automation | [desktop-control](../rust/desktop-control/) | Driver selection, verification and session management |
| Development commands | [dev-launcher](../rust/dev-launcher/) | `cargo native` builds, checks, source launches and staging |

### Build and test both workspaces

| From the checkout root | Workspace and lock | Build with a populated cache |
| --- | --- | --- |
| Host, runtime, worker supervision, development launcher and shared crates | [Root manifest](../Cargo.toml) · [Root lock](../Cargo.lock) | `cargo build --frozen -p variant1-host` |
| Desktop UI and platform integrations | [Desktop manifest](../rust/desktop/Cargo.toml) · [Desktop lock](../rust/desktop/Cargo.lock) | `cargo build --frozen --manifest-path rust/desktop/Cargo.toml` |

With Cargo's default paths, these commands write to `target/debug/` and
`rust/desktop/target/debug/` respectively. Each manifest resolves dependencies
against its own lockfile. [Fetch both](host/startup.md#launch-the-native-development-app)
before working offline. Run `cargo native --check` for an offline build of the
pair and a check of the CPython worker environment.

Run formatting, Clippy and tests for each manifest. Root `--workspace` commands
cover the root members only. Run the [desktop matrix](VALIDATION.md#run-the-rust-checks)
separately with `--manifest-path rust/desktop/Cargo.toml`. The default desktop
uses the source host. `bundled` resolves an installed host. `smoke` and
`bundled,smoke` add the [private test driver](desktop/smoke.md) to each layout.
Use `bundled` alone for release packaging.

## Installer composition

[Native release packaging](RELEASING.md) stages the Rust host, bundled Rust
desktop, frozen CPython worker, pinned desktop driver and managed browser.
The stage record identifies the installed tree. A separate manifest pins the
archive, stage record, platform receipt and external verifier. Platform
qualification runs the frozen worker from a fresh extraction. The Linux job
also checks disposable XDG installation and removal. Graphical tests and
Windows registration use separate on-device procedures.
