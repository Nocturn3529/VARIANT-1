# Architecture

VARIANT-1 has two desktop launch paths. Both keep a persistent CPython
interpreter for each live chat. See [source setup](SETUP.md) for prerequisites
and [the host guide](NATIVE_HOST.md#choose-the-host) for the development selectors.

## Desktop and host ownership

The [migration and rollback guide](NATIVE_MIGRATION.md) lists the owner of
each service, the Python worker roles and the checks for switching hosts.

| Launch | Desktop | Service owner |
| --- | --- | --- |
| `npm start -- --electron` without host selectors | Electron and React | The Python server owns the chat loop and local services. |
| Development with an explicit Rust listener in adapter mode | Existing desktop | Rust manages the listener, desktop identity and shutdown. One private Python service runs the chat loop. |
| `npm start`, `npm run dev` or `cargo native` | Rust desktop in `rust/desktop` | The Rust host in `rust/host` owns sessions, routing, tool admission and background work. It uses `rust/runtime` for worker and capability management. |

The native host starts chat kernels on demand. It does not start a Python
server or forward a failed operation to the adapter. The desktop authenticates
the host and checks its owner, instance, runtime and trial status before use.
The selected host holds the profile writer locks. A second window attaches to
that host with an authenticated, chat-scoped view.

The native app uses a separate profile by default. To inspect existing data,
stop the original writer, [verify a copy](NATIVE_HOST.md#check-a-copy-before-a-trial)
and open it with background jobs paused. An explicit turn can still have
external effects. After shutdown, [compare the saved history and receipts](NATIVE_HOST.md#compare-chat-history-after-a-trial)
before deciding which profile to keep.

## One model-facing execution path

Models use the historical `ipython(category, code)` action. Despite the name,
it runs a custom CPython REPL with top-level await, not Jupyter or IPython.

```text
model -> Python cell -> mounted proxy -> capability broker -> canonical service
```

ASTB exposes capabilities progressively, as they are needed. Python can hold
data, compose calls, create helpers, and transform intermediate results. The
backend service responsible for a resource remains its authoritative owner.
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

The desktop frontend is in `frontend/main-deck/src`. Electron lifecycle, IPC,
and native-window modules live at the repository root. Backend domain packages
include `kernel_runtime`, `session_catalog`, `session_runtime`, `browser_fabric`,
`desktop_fabric`, `execution_hosts`, `work_fabric`, `peers`, and `extensions`.
Provider calls use the backend model-routing path.

Desktop control uses the pinned cua-driver on every platform, below Desktop
Fabric. The model sees only the `computer` object. The backend starts the driver
on first use, checks it against the bundled `VERSION` pin, and restarts it after a
crash without replaying input whose effect is unknown. Each run drives its own
driver session, ended with the run so later input for it is refused. The driver
receives an allowlisted environment without provider keys, and its upstream
telemetry is off unless `VARIANT1_CUA_TELEMETRY=1`.

Desktop Fabric requests structured accessibility rows and a screenshot from
one driver snapshot, so control tokens refer to the view the model sees.
Static labels remain readable for verification. Only controls with driver
tokens can receive element-targeted input. The control page reports whether
the driver returned the full accessibility tree and its static labels.
Action receipts record the selected delivery. Background and semantic actions
use fresh evidence from the target window. Physical input also checks current
foreground ownership before recording a verified effect.

On Linux, Settings → Desktop control shows the window backend selected for
CuaDriver. On Hyprland, the backend passes the session's compositor identity
to the driver so it can discover native windows. This selection is independent
of Electron's `--ozone-platform` flag. A window must have a verifiable process
and window ID. Accessibility, input and window capture depend on the compositor
and the target application. On a Wayland desktop with XWayland available,
starting VARIANT-1 with `CUA_DRIVER_RS_ENABLE_WAYLAND=0` selects the X11
route for XWayland applications. [Pinned Linux driver documentation](https://github.com/trycua/cua/blob/37a981c7119f05a2ada3f3b41c1dd3a9f6779e2a/libs/cua-driver/rust/Skills/cua-driver/LINUX.md#wayland)

On macOS the driver ships as trycua's signed `CuaDriver.app`, because macOS gives
Accessibility and Screen Recording to the responsible app and VARIANT-1 has no
Developer ID. The backend checks the bundle's signature (`com.trycua.driver`,
trycua's team) before each launch, starts a private daemon through LaunchServices
so CuaDriver holds the grants across VARIANT-1 updates, and talks MCP to it
through `cua-driver mcp --embedded --socket`. On the first Mac launch, the
main Deck requests permission setup when it connects to the backend. CuaDriver
guides the user through any missing grants. The backend keeps the guide open
while macOS is waiting and confirms both grants with a read-only
`check_permissions` call. Users can retry from Settings → Desktop control.

Guided setup sends `mode:set` with `scope: "default"`, a `request_id`, and
the selected cloud provider and model. The backend validates the configured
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
accounts and remaining providers against the support matrix. OpenCode Go
workspace choices must belong to that workspace. The picker marks this
selection **Auto**. Resolving it neither writes preferences nor sends a prompt.
Reopening or sending in an existing chat does not run this fallback.

**Effort** lists levels available for the exact provider and model.
**Reasoning** offers a switch where the provider exposes only on and off.
Models that manage their own reasoning have no manual control. The Go
workspace refresh saves only recognized reasoning metadata alongside the
model IDs. A local table covers older connections and key-based providers.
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

`session_catalog.service` publishes categories, mounts, and disclosure; its
mutation manager delegates disposable execution to the mutation worker client.
Cross-category discovery indexes method names as well as capability roots.
An exact method search returns its owning root, category selection and up to
three matching call signatures without changing the mount. Local
`toolbelt.describe('object.method')` reads that pinned contract; unknown calls
on a mounted object list its actual methods and the documentation entry point.
A mount that displaces a user variable restores that binding on unmount.
`toolbelt.describe` accepts both `tools.read_file` and `read_file`. A successful
mount reports whether the worker has installed the new contracts. Inspect that
status before using a new method in the same cell.

`kernel_runtime.lease` owns one worker generation, while `continuity` coordinates
portable capture/restoration and `worker_bridge` carries capability proxies.
The separate `resources` module observes the interpreter and its owned process
tree without changing their lifetime. Resource protocols describe the process
and ownership interfaces used by that observer.

The [optional Rust supervisor](VALIDATION.md#rust-kernel-supervisor) sits
between a lease and its existing CPython command. The host still admits cells,
reserves generations, owns the process group or Job Object, and records effects.
The supervisor starts one interpreter and relays bounded REPL frames. The
interpreter connects directly to the existing authenticated capability bridge.
Disposable mutation workers use their original launch path.

On the supervised path the host checks the launcher's identity and the
interpreter's process membership before accepting readiness. Kernel status
reports the interpreter as `pid` and the launcher as `supervisor_pid`. A write
receipt confirms delivery to the interpreter's input pipe. Only the worker's
terminal event establishes the cell outcome. A lost receipt after dispatch
must never trigger automatic replay.

The independent [Rust host services option](VALIDATION.md#rust-host-services)
loads one shared library into the Python backend. The host still owns socket
I/O, request admission, generation and caller checks, cancellation, tool
dispatch and receipts. Rust authenticates incoming bridge frames and signs
outgoing responses, including progress, errors and streamed parts. The
CPython client and the model-facing tool API are unchanged. Closing a bridge
signals active calls and drains connection handlers, including clients that
have sent only part of a frame.

For `read_file`, the host resolves the path and opens the file once. The
native reader duplicates that open descriptor or Windows handle, scans in
chunks, and preserves UTF-8 replacement, line endings and whole-line limits.
It hashes the source and decoded text in one pass. The host compares device,
inode, size and modification time on the open handle before and after the
scan. A detected change rejects the result. Both paths share the display,
typed window, complete text and scoped artifact projections. A failed native
operation does not retry through Python.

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
until the pause succeeds or the user explicitly resumes. The goal can still be
active after a process restart if persistence failed. Each turn binds to the goal it can act on. A provider request carries
its goal identity from dispatch through settlement, including requests made
by children with inherited scope. The goal's counter adds uncached input and
output tokens, with cumulative usage applied once per request independently
of the usage ledger. Reaching the budget marks the goal `budget_limited` and
gives the running turn a wrap-up note before its next call. Automatic
continuations end at that boundary. Three empty automatic turns or three turns
of failed execution block a goal. A turn-ending error blocks it, and a provider
quota error marks it `usage_limited`. Resources keep their chat and tool
lifetimes. After a restart, active goals continue when their chat is idle.
Unfinished goals from the previous engine are carried over paused.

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
request receipt, the backend labels the projected conversation as an estimate.

Some providers send the same display text as both reasoning and a summary.
The first channel streams immediately. The backend waits to show a matching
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

The experimental endurance observer runs outside the isolated backend. Its SQLite
journal retains session identities, feed revisions, interventions and bounded
metadata samples. Agents receive an outcome-level mission and evolving resources;
the observer does not assign team work or synthesize continuation prompts. A local
lease prevents concurrent observers from owning one lab. Source commits and model
routes are pinned per phase; catalog checks reject unavailable or non-free routes.
Mixed phases use OpenRouter credentials only for OpenRouter, and Hermes's existing
OAuth proxy for Nous. The lab records advertised context limits and separate
reasoning policies; a model without an effort scale keeps its default reasoning.
Retained session routes are verified before continuation. Read-only peer summaries
count real request/result correlations without exporting message content; queries
have a time bound so diagnostics cannot stall the observer as history grows.
JSONL/CSV exports use a consistent database snapshot and bounded batches. Artifact
grades, continuous-operation evidence and recovery interventions remain distinct;
the controller does not claim full mission qualification from file checks alone.
Headless phase initialization pins a managed browser selection in the lab's own
Browser Fabric settings. Chromium provisioning and a local render check precede
Goal admission. Optional browser admission verifies a recent chat-scoped observation
and its content-addressed PNG, rather than trusting an agent's screenshot claim.
The observer exposes pending browser user-recovery operations without exporting
profile paths, URLs or error bodies; such waits end an unattended phase and retain
its cancellation evidence. Desktop browser selection and kernel deadline policy
remain separate from this test configuration.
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

The WebSocket reader accepts embedded-browser acknowledgements independently
of an ordered, bounded ordinary-command worker. Disconnect cleanup discards
unstarted commands and gives the active command up to ten seconds to finish,
then releases the view attachment. Browser acknowledgements awaited from the
closed socket fail immediately rather than consuming that grace. ASGI cancellation is preserved after cleanup.
Native and detached turns can publish through the host event sink after their
original socket closes; foreground disconnect cancellation retains its existing
ownership rules. Response delivery failure never changes a committed operation
into a rejection.

Hub fan-out uses a bounded ordered outbox per socket. A slow observer can catch
up; a socket that falls beyond its queue budget closes for reconnect and
resynchronization. Tokens first target the owner, then surviving chat views or
the native event sink. A failed display send does not abort canonical execution.
Native token/thinking publication enqueues without waiting for a slow Deck;
terminal frames retain the same ordered outbox.
Browser viewport and capture layout waits have bounded timer fallbacks for
occluded windows whose animation frames stop. Capture waits for visible layout
to settle before pinning image provenance; ownership and document fences remain.
Retained pages belonging to a background chat may be captured without selecting
that chat. Native capture temporarily unthrottles the hidden guest, verifies its
owner, attachment, host and document, and restores its current idle policy.
Image coordinates use the captured DOM's CSS dimensions; pending hidden-pane
geometry must not mislabel a frame. Visibility diagnostics report native
presentation separately from the renderer document's visibility.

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
catalog access is not authenticated inference qualification; no OpenCode OAuth
or anonymous Free profile is shipped.

The Electron backend watchdog records health-probe failure reasons and elapsed
time. A constant-space, once-per-second backend sampler exposes last/maximum
event-loop lag through `/health`; sustained stalls produce rate-limited logs.
These measurements do not change retirement decisions. After its
normal grace period, recent structured work completions on the currently owned
process pipe defer retirement for timeouts or connection failures. Ordinary
output and request starts do not extend that interval; identity mismatches do
not gain the exemption. Recovery remains bounded after completions stop.

Quitting the desktop requests graceful backend shutdown. Closing a window to
the tray keeps the desktop process alive. The backend records the launching
UI's PID in its handshake and watches that process independently of WebSocket
connections. If the UI disappears, the backend follows the same shutdown path
to stop its workers, kernels, terminals and managed services. A newer process
using the same PID cannot inherit ownership. A lost desktop log reader can
no longer interrupt this cleanup. Standalone backends have no UI lifetime.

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

Review presents bounded unified patches in collapsible file cards with old/new
gutters, safe code tokenization, and virtualized rendering. Its Changed files
sidebar is hidden by default and opens on the right. Uncommitted, staged, and
unstaged scopes inspect the current worktree and index. All commits compares a
selected branch tip to its merge base with a detected or explicitly chosen base
ref; this net branch delta is independent of history pagination. Automatic base
discovery uses repository remote-default metadata or a valid configured default,
and reports unavailable or ambiguous bases rather than assuming the repository
root or feature-branch upstream. Branch history includes every commit reachable
from the tip beyond that base. All branches history includes local and remote
branch tips, with resolved tips pinned across pages; it excludes tag-only and
stash history.

Individual selected commits have separate first-parent patches, including root
and merge commits. Their file list is a path union and their totals sum the
selected edits; it does not include unselected intervening commits or claim to
be one net branch delta. Historical patches do not link their line numbers to
current source. Current-file navigation is available only where a live comparison
can identify the current line. Counts expose incomplete observations, and binary
file changes remain distinct from text-line counts.

Read-only Electron observations bound branches, history, file lists, patches,
and unchanged-context expansion; binary and truncated output are explicit.
Concurrent cards share verified selection/file observations for at most one
second with at most eight cached selections. Selected patch sections share one
display-size budget. Repository watcher events and Git
mutations invalidate those observations. This view provides no per-turn edit
attribution, split view, whitespace toggle, or wrapping option. File-level Git
actions retain sender, path, and recoverable-discard protections. Commit, push,
and pull-request operations can be requested through the agent rather than a
Review footer.

### Chat ownership and browser handles

Files, Review, Terminal and browser panels follow their owning chat, including
in detached windows. The current prompt names that chat. Agents can compare
`session.status()['chat_id']` with `page.owner_chat_id` or an execution
handle's `metadata['owner']['scope']['chat_id']`. Two chats in the same
checkout can modify the same files. A Git diff alone cannot identify who
made an edit. Restoring a docked Terminal panel after Quit does not restart
its process.

When a model opens a new built-in browser tab in the displayed chat, the Deck
selects that tab in the chat's browser. A visible detached browser can receive
its owner's new tabs while the main window displays a different chat.
The same rule applies to the first real navigation of an implicit blank tab.
The backend tags bootstrap and recovery requests with `internal: true`. These
requests, reads and screenshots leave the panel alone.
A saved URL is only used to restore an empty browser. The Deck keeps tabs
shown to the user through panel toggles and end-of-turn cleanup. Unseen
temporary tabs can still be cleaned up unless marked for handoff or delivery.

The built-in browser's durable `main-deck` profile ID identifies the host.
Electron reports `page.storage_scope == 'chat_until_quit'` when it confirms
temporary site data for the owning chat. Tabs in that chat can share a sign-in.
Other chats have separate site data. Restoring a URL after Quit does not
restore a login or an unsent form. Check the live page before assuming an
account is signed in. Explicit external profiles keep their own settings.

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

Native browser moves retain their live pages. Browser guests start with
normal throttling and become unthrottled after
their native attachment is visible; parked or hidden pages return to normal
throttling without losing their document. This avoids a process-wide rendering
override and the hidden-creation capture-surface race. Capture waits for paint under a bounded deadline and
retries only an unavailable compositor surface; it does not reload a page or
repeat page JavaScript. Electron 42.9.2 supplies the upstream hidden-view fix.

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

Keep persistent service ownership in the backend and render its state through
the frontend protocol. Handle resource/chat identity and stale asynchronous
results explicitly. Test changes in isolation from personal models, accounts,
browser profiles, and runtime data. See [Validation](VALIDATION.md).

Each renderer's backend connection owns and releases its status subscription.
This includes docked chats borrowing the parent window's bridge, whose callbacks
must be removed when the child connection stops.

Fresh workbenches keep empty side panes hidden until requested or a first project
is selected. Saved layouts and explicit visibility changes take precedence.
The Sessions sidebar stays on the left. Each chat opens in its own tile. Restoring an
older layout separates stacked chats and preserves the selected tool tab.
The empty chat canvas defaults to Meadow. The chat ID determines which
mascot appears, so moving a chat between windows preserves its visitor.
The renderer loads the artwork separately, respects reduced motion and
removes the scene on the first message. **Settings → General → Appearance →
New chat canvas** includes a logo-only option. Model readiness comes from
the backend for the chat's selected route.

The composer inserts a peer mention as visible text. Sending a request to
another chat requires an explicit action in **Peers**. At widths of 980 px
or less, the toolbar hides the center layout controls and keeps history
and right-side tools available.
The Mutation button in the window footer controls tool authoring for the focused chat.
Activated overlays stay available when authoring is off. An active turn blocks
changes. After `run:settled` the client fetches the current state again, since
another turn may already have started. Direct `chat:runtime:get` and `chat:context`
replies echo an optional `request_id` of up to 200 characters. A lost mutation
acknowledgement triggers a read of the current setting before any further change.

Production renderer builds strip fixture event ingress. The separate development
entry and fixture payloads are excluded from packages. Runtime stop hooks dispose
view polling; leaving or closing Overview does not leave its telemetry timers
running against an inactive connection.

### Installer composition

[Native release packaging](RELEASING.md) stages the Rust host, bundled Rust
desktop, frozen CPython worker, pinned desktop driver and managed browser.
The stage record identifies the installed tree. A separate manifest pins the
archive, stage record, platform receipt and external verifier. Platform
qualification runs the frozen worker from a fresh extraction. The Linux job
also checks disposable XDG installation and removal. Graphical tests and
Windows registration use separate on-device procedures.

### Legacy Electron packages

Windows and Linux preview packages are unsigned. On macOS, the development launcher
and packager ad-hoc sign Electron and its nested code. The packaged app seals the
frozen Python runtime and preserves CuaDriver's vendor signature.
Legacy installers have their own startup, update and removal procedures.
Release notes record the exact build source and qualification limits; a current
source checkout can be newer than a published binary.

The retired avatar overlay no longer has a separate `/ws/activity` socket or
an `activity_token` in the startup record. Main Deck receives activity through
its authenticated `/ws` connection. Start hidden starts the tray and backend.
Normal startup opens Main Deck.

React, p5, and xterm are build dependencies compiled into the renderer, rather
than duplicated in production `node_modules`. Personal configuration and plugins
are excluded from installer defaults. The build retains both frozen Python
runtimes, the native CPU/CUDA fallback, and browser provisioning. Retaining these
components is not a claim that every hardware combination has been qualified.
The fallback build requires matching Electron and backend handshake versions.

The baseline dependency lock and both frozen runtimes exclude offline speech
engines. Kokoro voice enumeration and WAV synthesis use a configured, user-owned
HTTP service through the existing speech provider; no model-facing tool or
second agent loop is added. Whisper uses a user-provided executable/model
sidecar, and cloud speech uses its HTTP adapters. Optional source-only Kokoro
dependencies are separate from the baseline lock.

Frozen checks verify the absence of offline speech payloads, clear behavior when
speech is unconfigured, and WAV transport through a configured HTTP fixture.
These checks are not a speech-quality benchmark or a substitute for release
qualification. See [Release process](RELEASING.md).
