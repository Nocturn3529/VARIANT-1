# Inference, telemetry and usage

[Host guide](../NATIVE_HOST.md) · [Local models, servers and recipes](../desktop/models.md)

- [Local inference](#local-inference)
- [Local performance](#local-performance)
- [Model usage](#model-usage)

## Local inference

Use **Settings → Application → Diagnostics → Run checks** to inspect the saved configuration from the main window. The settings check reads credential formats, the selected model route and recorded MCP status. The runtime check inspects local installation records and configuration. Neither check validates a key with a provider, starts a model or tests a network connection.

The main window sends `doctor:run` and `inference:doctor` with separate request IDs. The replies are `doctor:result` and `inference:doctor`, each with a summary and findings. Use an empty `runtime_id` for the selected runtime and `findings_only: true` to omit the installation targets and their file paths from the runtime report.

About and Diagnostics read the default model and scheduler status with `desktop:health:get`. The separate **Check for updates** action sends `desktop:release:check` with a fresh request ID and explicit confirmation. Only a regular main window can request this lookup. The host reads the latest stable release metadata from the project on GitHub and returns a version string. It accepts no alternate address and does not download an installer.

### Existing servers

For an existing MLX, vLLM, SGLang or OpenAI-compatible server, open **Settings → Models → Existing server** in the main window. The host checks the saved local mode, runtime, model ID, context size and anonymous loopback address. `doctor:run`, `inference:doctor` and `inference:attachment:get` use the same eligibility checks without contacting the server. When no connection can be reviewed, a successful attachment read includes a fixed `unavailable_reason` code. Invalid values and credential names stay out of the diagnostic.

Review the exact destination and model before choosing **Connect**. The host checks the advertised models on one HTTP connection and uses that connection for this chat. After it closes, review the server again before sending. The saved route stays inactive until you reconnect or select another model.

For an already running llama.cpp server with `local.autostart` set to `false`, configure the absolute path of the selected GGUF. Both the Rust and Python hosts check the model path reported by `/props` on the HTTP connection that will receive the prompt. Use a trusted server that supports persistent HTTP/1.1 connections. A closed connection or a different model can leave a request unavailable. Verify the server and model before trying again. A matching path is a claim by the server and does not authenticate the process.

The `hello` and `config` messages report `engine_ready` for the local process. For a local route, `model_ready` also requires that the ready engine matches the selected model and has finished switching. An ejected model stays selected and reports `model_ready: false`. Reading these fields does not start the engine. A configured cloud route can be ready while the local engine is off.

### Local model files

Read `local-models:get` to inspect the installed files and selected runtime. On a host with `guarded_controls`, include the chosen row's `id` as `model_id` and its `file_identity` as `expected_file_identity` in `local-models:activate`. Include `runtime.model` as `expected_current_model` and `runtime.instance_id` as `expected_instance`. Use an empty string for a missing process. To stop a running managed model, send `local-models:eject` with its nonempty `expected_instance`. If the file or process changed, inspect the library again before making a new choice.

For a split GGUF, select the first part. The host checks all numbered parts and the declared projector at selection, before launch and on reuse. An incomplete set, a linked component or an unexpected file replacement invalidates the selection. Re-select a manually managed model after replacing a part. New managed downloads include a file identity record. A copy that changes file identities may need to be imported again.

The native host records the files allocated to each unfinished download. Recovery removes matching temporary parts and preserves unrelated files. An interrupted removal restores the model if the host has no committed removal record. Otherwise the host finishes removing only matching files. Unexpected files or a conflicting receipt result in a warning under `local-models:get`. Keep the affected directory and its record together while investigating the warning.

The native desktop uses `hub_review` from an explicit main-window `local-models:get`. Request `local-models:review` for each search, file list, download or cancellation. Review the exact action and, for downloads, every file in the manifest. Confirm or decline with `local-models:confirm`, a fresh request ID, the review ID, the unchanged action and a Boolean `approved`. Reviews are single-use and expire after two minutes. Use the same connection throughout. A new inventory invalidates previous reviews. Anonymous access is the default. A saved key requires a separate choice for each request. Listing a repository pins a commit for the reviewed download. Downloading a model does not activate it.

The main window can use `local-models:search`, `files`, `download`, `cancel` and `delete` with a request ID. Discovery contacts Hugging Face only on request. A configured Models credential is sent to the catalog origin only. The host resolves a branch to a commit, checks all GGUF parts and the optional projector, then stages the files under the profile. It verifies size, header and any supplied SHA-256 before publishing a complete directory without overwriting an existing one.

Use `local-models:get` to recover a transfer after reconnecting. Reusing the same request ID and selection returns the retained job. Changed selections require a new ID. After restart a verified complete publication counts as done and unfinished work stays interrupted. Eject a running model before deletion. Only an owned download with a matching manifest and no unexpected files can be removed through this interface.

### Hardware telemetry

`hardware:telemetry` samples CPU and memory on demand. It includes the Rust host, live Python workers and the managed local model process. It omits unrelated applications. CPU use requires two samples. The operations view keeps up to 180 samples in memory.

On Linux and Windows, an authenticated telemetry request or a request to `/gpus` can also collect NVIDIA device memory, utilization, temperature and power readings. The host looks for `nvidia-smi` in trusted system locations only when asked. Queries share a 1.5-second deadline and the host can reuse a sample for 750 ms. Unsupported metrics stay empty. A restricted `CUDA_VISIBLE_DEVICES` or `NVIDIA_VISIBLE_DEVICES` setting suppresses the probe. Per-process figures include only the app’s own processes.

### Engine and model installation

The native host scans the profile’s `models/user` folder. Use a managed installation or set `local.binary` in `config/llm_config.json` to a trusted llama-server executable. Qualify the model in `action_surface.support_matrix`. Changing a session to another installed model can start the server. The host verifies its model identity before accepting a reply, preserves other chats’ pinned routes and rolls back a failed switch. Eject stops a managed server and its children. An externally managed server with `autostart` disabled must report the configured model path on loopback. Its lifetime stays with its operator.

`model:options`, `capabilities:get` and the local inventory are passive. A main window can request a managed llama.cpp installation when `inference:platform` reports `local_runtime.native_install` and the target is manageable. Send `inference:install` with a fresh `request_id`, `runtime_id` set to `llamacpp`, `target_id` set to `managed-binary:llamacpp`, and `operation` set to `install`, `update` or `repair`. Choose `auto` or a listed backend. The request can download the pinned release from GitHub and restart the active managed server. It does not download model weights. The installer checks the pinned size and SHA-256, validates unpacked files and probes the reported build before activation. A repair preserves an altered installation and can obtain a separate verified cache entry.

If an installer lost its lease after starting, either host can report `outcome_unconfirmed: true`. Inspect the installed build and the saved runtime settings before deciding whether to start another installation. Neither host automatically repeats that interrupted operation. A lease that expired before the installer started can return to the queue.

Read `inference:install:jobs` to recover progress after reconnecting. Cancel with `inference:install:cancel`, a fresh `request_id` and the exact job `id`. Python and Rust show each other’s pending jobs and allow cancellation. Each host runs only its own job kind. If the runtime or saved settings change before activation, refresh the inventory before starting a new request. A failed settings write causes the host to try to restore the previous running model. The release tests use synthetic archives and a simulated local server. Live downloads, hardware acceleration and real inference still need validation.

Use `inference:operations` in the main window to inspect saved runtime, install and benchmark records. A missing measurement stays unavailable. Reading these records does not launch an engine, run a benchmark or contact a provider.

### Recipes and nodes

The main window can save or remove inference recipes and nodes, and import a recipe from an existing node. Send a unique `request_id` and include the last `updated_at` as `expected_updated_at` when editing a record. A node cannot be removed while a recipe names it. Automatic recipe launch remains unavailable here. Disable an existing automatic launch before changing its target. A Python host can still run a saved automatic launch on startup.

For a saved `llamacpp` recipe, send `inference:recipe:launch` with its `id` and a fresh `request_id`. The host uses the managed llama-server and an installed GGUF model. Launch settings come from the local engine configuration. A saved recipe’s extra arguments and environment stay private and are ignored by this launcher. Launches for remote nodes and other runtime types are unavailable here.

The initial `inference:runtime:process` reply identifies the job. Read `inference:recipes` for its current state. Repeating an identical launch request returns its original job. Use `inference:recipe:cancel` with that `job_id` to cancel pending work. A queued launch belongs to the host that created it. A pending launch on either host prevents a second launch.

On a regular main window, `queued_python_launch` can identify a remote or
unsupported recipe queued by Python that has never started. To cancel only
that request, send `inference:recipe:cancel-queued` with its `job_id`,
`recipe_id` as `id`, `proof` as `expected_proof` and a new `request_id`.
The proof lasts up to five minutes on the same connection. Verify the
matching `inference:recipe:cancelled` reply, including `checked_proof`.
Refresh if the result is uncertain. Saved automatic launch preferences
still apply when you reopen the previous app.

Each recipe exposes `crash_loop` with `failures`, `blocked` and `window_s`. Three failed launches or unexpected exits within five minutes temporarily block a new launch or restart of that recipe. A repeated request with its original ID can still retrieve its existing job. Deliberate stops and cancellations do not contribute to this count. The counters live in the host process. Refresh the list to check whether an older failure has expired. A managed llama.cpp recipe requires an explicit launch after a crash.

Use `inference:runtime:restart` or `inference:runtime:evict` with the active recipe `id` and its `process.instance_id` as `expected_instance` to replace or stop its server. Each restart targets the process selected at admission. A direct model switch revokes the previous recipe’s control over the process. If a switch fails or is cancelled, the engine attempts to restore the prior model and its recipe controls after checking file identities.

### Benchmarks and telemetry

Send `inference:benchmark:start` from the main window with a fresh `request_id` and optionally a model, endpoint, prompt and round count. Omitting the endpoint uses the selected local model. Explicit endpoints receive the prompt through their OpenAI-compatible chat API with no credentials or redirects. The default is three rounds, with a maximum of ten and a prompt limit of 2,000 characters. Use `inference:benchmark:cancel` with the job's `id` and a new request ID to stop. Read `inference:benchmarks` for progress and completed results.

The host retains up to 250 benchmark reports locally and returns the latest 100. Each report identifies the endpoint and model and includes timing, throughput, token counts and a memory sample. When the endpoint omits usage, counts approximate output using nonempty streamed content fragments. Benchmark history excludes the prompt and generated output. Interrupted runs do not resume.

Only `inference:node:probe` requests node diagnostics. It reads the registered model list, checks that the node and its credential are still current, then queries the management endpoints. Redirects are disabled. A service credential is bound to the configured base URL and is omitted for a separate management URL. Legacy environment-variable credentials require explicit reconfiguration. Results stay in memory and a changed registration invalidates the report.

Send `inference:telemetry` from the main window for local model activity. The first read also subscribes that connection to changes, grouped into 200 ms intervals. The latest active request takes precedence over the last finished request. The five-minute window summarizes up to 512 completed, failed or cancelled requests. Live counters reset on restart. Opening the monitor leaves the model stopped if it was idle.

`inference:operations` includes the same live snapshot and up to 40 recent requests. Local chat, context summaries and HTTP requests share a history of up to 2,000 entries under `data/inference`. Entries contain a generated request ID, model file name, source, status, timings and counts. They omit chat IDs, full model paths, endpoints, prompts and generated text. When the server omits token counts, the display uses streamed chunks as an estimate.

### Local HTTP routes

The local HTTP routes require the host bearer token. Read `/status`, `/v1/status`, `/recipes` or `/runtime/targets` for passive inspection. Fetching `/v1/models` can start the selected model. Send a JSON object of at most 64 MiB to `/v1/chat/completions`, `/v1/tokenize` or `/tokenize`. Chat accepts the selected file name, `default`, `variant1-local` or an omitted model. Each request leases the same local engine used by chat. A streamed reply holds the lease until completion or disconnect. The host sends its own request to the verified local endpoint, strips caller credentials and cookies, and disables redirects and retries. Request history records timing and counts without prompts or replies. Live GPU sampling remains unavailable.

`POST /launch/{recipe_id}` queues a saved local recipe through the same job service as the main window. Include a unique `request_id` and the recipe’s `expected_updated_at` to bind the request to the reviewed version. An identical request ID for the same launch returns the prior job. Check `/recipes` for progress. `POST /evict` waits for the current stream and refuses to stop a replacement process. Include the recipe `id` and `expected_instance` for a specific recipe, or just `expected_instance` for a direct selection. Both routes accept an empty body for older callers or a JSON object of up to 4 KiB. A bodyless launch gets a new request ID every time. Check status after a lost reply before sending another request.

### Diagnostics and recovery

`doctor:run` reports local configuration issues without contacting providers. The main window can change `local:prewarm:set`. Automatic warmup requires a saved preference, managed startup explicitly enabled and a verified local model and executable. It leaves an externally managed listener alone. Eject stops a pending launch and preserves the preference.

The main window can inspect or change `provider-recovery:get` and `provider-recovery:set` settings. Each turn uses its initial policy. After a definitive first-request failure, `provider-recovery:offer` can suggest other eligible routes. Changing models and submitting again require user action. A cooldown expires without sending a request. A partial stream, ambiguous transport failure or response after tool execution never causes automatic resubmission.

When an HTTP 200 stream carries a provider failure, usage limits retain `status_code: 200` and add `stream_error: true`. A recognized error also sets `stream_status_code`. Numeric retry hints from the stream round up to whole seconds and stop at four hours. A failed or truncated response keeps any reported usage in the request ledger. Check `route.disposition` for the completion reason. A truncated or invalid tool batch executes no calls.

Interactive cloud and local turns can display reasoning text and summaries returned for the client, subject to the selected route and outgoing request. The host recognizes structured reasoning fields, supported provider events and leading `<think>` or `<thinking>` blocks in Chat Completions replies. It can request thought summaries on supported Gemini API chats. It excludes encrypted and redacted blocks, signatures and private replay data.

Each `thinking` frame carries a `summary_source` of `provider_reasoning` (ID prefix `thought_`) or `provider_summary` (prefix `summary_`). Accept only increasing `summary_revision` values for a page belonging to the same chat, ticket, admission, run and segment. A frame replaces the text for its `summary_id`. Group pages by segment and source, ordered by `summary_page` starting at 1. Drop cancelled or discarded passages. Successful turns save display metadata in `provider_summaries`, excluded from tool counts, model history and usage records.

The host applies display redaction before splitting passages into 16,000-character pages. A turn can carry up to 200 pages and 1,024,000 characters across all steps and both sources. The existing transcript size limits still apply. The final snapshot repairs skipped live updates and marks passages shortened to fit the display budget.

## Local performance

In a main window with `performance_summary`, request `performance:summary`
with only a fresh `request_id` and the current `session_id` alongside the type.
Display the matching successful result in that chat. Refresh manually to
take another sample. The CPU percentage measures the whole system over a
short interval. Available and total memory are in bytes. An unavailable
measurement is null.

Local counters cover this host's llama.cpp traffic across chats. Active
requests are counted separately. The last five minutes include up to 512
requests that completed, failed or were cancelled since this launch.
Output tokens count successful requests. Average time to first token and
decoding speed use only successful requests with a positive measurement.
Reading the summary starts no model, provider request, GPU helper or
subscription. It returns no process, chat, request or model identifiers
inside the result.

## Model usage

A main window with `usage_summary` can request `model:usage:summary` for the
current `session_id`. Include a fresh `request_id` and set `days` to 1, 7 or
30. Display the matching reply only on that connection and in the same chat.
The profile totals cover the inclusive UTC dates shown. They count recorded
local and cloud attempts, including failures and cancellations. A partial cost
excludes unpriced requests. An unavailable cost has no amount. A missing
ledger or unconfirmed aggregate update deserves review before relying on
these numbers. A failed read leaves the totals unknown.

The Rust host records request metadata in `data/model-usage.sqlite3` and aggregate
counts in `config/cloud_usage.json`. Keep these files private to the profile.
Keep the accounting files together. Stop all writers before inspecting or copying them.

Recent attempts show the current chat's entries among the last 32 requests
held in memory across the host. This list starts empty on restart and is
independent of the date range. The summary omits account names, prompts,
outputs, model identifiers and image content.

The main window can request `model:usage` and `cloud:usage`. For a single request, use `model:request_manifests` with the exact `manifest_id` and owning `session_id`. Without a filter, the host returns the most recent 32 entries in memory. A detached chat sees only its own entries. The manifest records request metadata, timings and reported token counts. It excludes prompt text, images, tool values, endpoint URLs and headers. A failed usage write never causes a second provider call.
