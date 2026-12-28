# Tools, permissions and plugins

[Host guide](../NATIVE_HOST.md) · [Child agents, Python and approvals](../desktop/tools.md)

- [Short-lived helpers](#short-lived-helpers)
- [Reviewing speech and dictation](#reviewing-speech-and-dictation)
- [Reviewing a desktop action](#reviewing-a-desktop-action)
- [Direct MCP controls](#direct-mcp-controls)
- [Reviewing file changes](#reviewing-file-changes)
- [Plugin review](#plugin-review)

## Short-lived helpers

The native executable can run the following operations without opening the listener or starting the agent. A successful operation exits with code 0. An operation failure returns 1 and invalid arguments return 2.

- `--workbench-file rename <absolute-source> <absolute-target>` changes a name without overwriting a competing entry. An existing destination produces `destination_exists` on standard error. The desktop validates the project, file identity and user intent before submitting the paths. Unix paths can contain non-UTF-8 bytes.
- On Linux, `--workbench-file metadata <absolute-original> <absolute-stage>` copies metadata to a distinct staged regular file before the desktop publishes an edit. The Rust desktop can also use `variant1-workbench-files` directly on Linux and macOS.
- `--cleanup-searxng <absolute-profile>` runs after the owning host exits. It checks ownership and local managed settings before attempting cleanup. A missing container record requires no action.

## Reviewing speech and dictation

The [private worker build](../../worker/variant1_worker.spec) includes Edge TTS, which uses a network service. It excludes the Python modules for Piper, KittenTTS, NeuTTS and offline Kokoro. Copying voice models into a packaged installation will not enable those engines. A separately configured Kokoro HTTP service and a user-supplied whisper.cpp executable have their own setup requirements. A configured endpoint can still be unreachable.

The main window reads `speech:settings:get` with a fresh `request_id` and the viewed `session_id`. A successful `speech:settings` response contains `voice.tts`, `voice.stt` and a single-use `revision` for that window and chat. Showing the providers makes no network requests. Review the destination before sending any text or audio. A local server can forward requests to another service.

For a confirmed profile change send `speech:settings:set` with the same `session_id`, a fresh `request_id`, `expected_revision`, `approved: true`, `key` and `value`. Use one of `tts_provider`, `stt_provider`, `voice`, `speed` or `auto_tts`. The speed range is 0.25 to 4. Choose available providers and a listed voice. Wait for the matching `speech:settings:saved` response and read the settings again. Turning off automatic playback is possible even when the selected service is unavailable.

When `voice.provider_options` is true, a regular main window can request one provider’s fields. Add `"editor":{"capability":"tts","provider":"openai"}` to a fresh `speech:settings:get`, substituting the desired provider and `tts` or `stt`. Only this explicit read returns `voice.editor`, which can include local model or reference file paths. Display the destination and proposed changes. After approval use that read’s five-minute revision once with `speech:settings:set`, key `tts_options` or `stt_options`, and a value such as `{"provider":"openai","fields":{"voice":"coral"}}`. Send only changes to the offered fields. A provider edit cannot select a provider, play a sample or move a credential. On success read the same editor again and verify each changed value. See [Voice settings](../desktop/voice.md#voice-settings).

Manual playback of a saved assistant message requires both `speech_reply: true` and `speech_sample: true` on a regular native main connection. Send `speech:reply:review` with the loaded `session_id`, the visible assistant `node_id`, `text_sha256` of the exact UTF-8 message text before trimming, and a fresh lowercase UUID v4 `request_id`. The host checks branch membership, the displayed text and the 12,000-character limit. A matching `speech:reply:reviewed` with `ok: true` and status `review` supplies `voice` and a one-use `revision`. Review the text with outer whitespace removed and the exact voice selection, destination and credential use. The read sends no reply text to a provider.

After explicit approval, send `speech:reply` with the same session, node and digest, a different fresh `request_id`, `approved: true`, `expected_revision` and `choice`. Copy only `provider`, `voice`, `speed`, `destination` and `credential` from the checked `voice.sample` into `choice`. The host reads the saved text again and checks the window, voice and credentials before synthesis. The revision expires after five minutes and cannot authorize a settings change or a fixed voice sample.

Match `speech:reply:result` against the session, node, digest, revision and approval request. Only `ok: true` with status `ready` can carry playable `audio` and `mime_type`. The reply limit is 11 MiB before base64 encoding. When valid audio exceeds this limit, the host returns `ok: false` with status `too_large` and no audio. A size limit reached earlier at the provider or engine can result in `unavailable`. A provider may have already processed and billed that request. To stop while waiting, send `speech:reply:cancel` with the same five identifiers. Discard late results on stop, transfer, chat change or loss of the connection. A missing result or status `unavailable` can follow a provider request. Never resend it automatically or fall back to `tts:preview`.

For a confirmed recording use `voice:transcribe` with `request_id`, `session_id`, `expected_revision`, `approved: true`, `audio` and optional `language`. Send a base64 WAV with a 44-byte header, mono 16-bit PCM at 16 kHz and a maximum decoded size of 8 MiB. To cancel, send `voice:transcribe:cancel` with the same request and session IDs. Accept only a matching `transcript` response. Cancellation cannot recall audio already sent to a service.

The revision expires after five minutes. A new read, a settings or credential change, leaving the chat, transferring it to another window or disconnecting can invalidate it earlier. On refusal or an uncertain result, refresh the status and require a new decision. Never resend a recording automatically.

The same read includes `voice.credentials` with schema `variant1.speech-credentials.v1`. When `access` is false, review service credential access and restart after enabling it. Each editable item names the capability (`tts` or `stt`), provider and its standard HTTPS destination. Custom endpoints, including loopback overrides, and ambiguous credential sets are omitted. The `stored` flag refers to a dedicated key. When `shared_provider` is present and nonempty, removing a dedicated key may restore access through the model account. Automatic narration may start using the selected output provider on the next reply.

After explicit confirmation send `speech:credential:save` with a fresh `request_id`, the same `session_id`, `expected_revision`, `approved: true`, the exact `capability`, `provider` and `destination`, and `operation` set to `set` or `clear`. Include `key` only for `set` (1–8,192 printable ASCII bytes, no spaces). A successful `speech:credential:saved` echoes the request and session IDs and the operation, capability, provider and destination. It never echoes a secret. A save changes the dedicated key for that capability across the profile. It preserves the voice selection and model account and makes no provider request. Read settings again to see current availability.

If a profile returns to Python, a dedicated speech key still belongs to its
provider and address. A key saved without an address is limited to the
provider's standard destination. A malformed, disabled or conflicting pool
can make a provider unavailable. Review the account and its address before
replacing the key. Speech requests stop on redirects.

## Reviewing a desktop action

On supported macOS installations, the main window registers with `desktop:review:register` to receive requests. Permission to use the operating system driver and consent to an individual action are separate. Even listing the windows requires a fresh decision. The operator should check the app, window, target, literal input, and whether the action will send a screenshot or text to the model. Decline any request that might expose private information.

The host sends `desktop:review:request` only to the registered main window viewing the initiating chat. The preview identifies the operation and the exact turn, kernel generation and workspace revision. Its digest is SHA-256 of the compact UTF-8 JSON with recursively sorted keys and the `preview_digest` field omitted. Private driver tokens stay in the host. A response must match the chat, run, admission, request, approval and digest and include an explicit boolean decision. A file review cannot authorize a desktop action.

Approval covers one action. A decline, a two-minute timeout, leaving the chat, losing the connection or stopping the turn invalidates a pending request. A missing receipt after dispatch can mean the action already happened. Check the target before considering a new command. View handles expire when the turn ends.

The socket tests disable the driver. Synthetic driver tests cover positive dispatch and lost replies without screen or keyboard access. Real-device behavior remains unverified.

## Direct MCP controls

A trial can inspect saved server entries and preview a specification. It blocks
connection changes, probes and calls, including connector operations requested
by notebook code. A saved entry alone never authorizes a connection in a trial.

Only the authenticated main window can issue these requests. Include the viewed `chat_id` and `request_id`. Inspect the exact command, destination and inputs before approving a server or a call. A stdio server runs local code.

1. Send `mcp-v2:server` with `action=preview`, `server_id` and the proposed `spec`. Omit `spec` to preview a saved registration. The reply identifies the server and its specification digest. Check that digest against the configuration you reviewed. Send `action=connect` with the same spec or `action=reconnect` without a spec for the saved one. Include `approved: true`, the returned `review_id` and `spec_digest` as `approved_spec_digest`. A trial returns a digest for inspection only.
2. Read `mcp-v2:catalog` for a current lease. To preview a tool call, send `mcp-v2:invoke` with that `lease`, `operation=call`, the exact `arguments` object and `preview: true`. Set `mcp_request_id` to identify the attempt or let it default to `request_id`. The host checks the lease and arguments against the cached schema without calling the server.
3. After explicit approval, send the identical invocation without `preview`, adding `approved: true`, the returned `review_id` and `invoke_digest` as `approved_invoke_digest`. Keep the same request IDs. The host checks the live lease and schema again before dispatch.

The host issues one pending MCP review per main-window socket. A new preview supersedes it. Each review expires after two minutes and binds the chat, workspace and owner. A server review also binds the current registration. If another connection disconnects, replaces or removes that server, check the current state and preview again, even if the spec is unchanged.

An invocation binds the exact server generation, tool, arguments and request IDs. A matching decline consumes the review. An identical approved retry on the same live connection can read a saved receipt for one of the last 32 invocations while the lease and approval record are still valid. It cannot dispatch the tool again. Never use a fresh ID to retry an uncertain effect. After reconnecting, obtain a new lease and review each new call.

Use a matching host and desktop. A client that only sends the digest cannot connect or invoke a tool, and the desktop refuses to confirm a server preview without a valid review ID and expiry.

Tools need a local object input schema. The host supports typed properties, arrays, required fields, enums and simple bounds. When a schema defines named properties, extra arguments require explicit permission in `additionalProperties`. The host rejects unsupported constraints such as references or schema alternatives before calling the tool.

For a direct server with `credential_refs`, include only the reference names and destinations in the preview. After checking the spec, use `action=connect` with that same spec, its approved digest and a separate `credential_values` object mapping each referenced name to its value. A credentialed stdio connection requires an absolute executable path. The host holds those values in memory for that chat, endpoint, exact field and connection generation. It passes them only to the approved server. That server must be trusted to handle them. Use a new explicit connect to change a value or reauthorize after a disconnect. The saved server record contains references only. The host never substitutes a model account.

A project change disconnects the chat’s servers. No direct server reconnects automatically. Plugin credentials and references without an authorized grant remain unavailable.

## Reviewing file changes

Only the connected main window that started the turn can review an `apply_patch` request. The window registers with `patch:review:register` on each new connection. A `patch:review:request` includes the complete proposed changes, absolute paths and a digest. The host rejects previews larger than 512 KiB or containing more than 50 paths. The window has two minutes to return a single decision for that request, turn and digest.

Switching chats, disconnecting, stopping the turn or declining cancels the review. Before applying an approved edit, the host checks the project and kernel generation again and the runtime verifies the original file and parent directory. A `patch:review:ack` acknowledges a decision. Check the tool receipt to confirm whether the files changed. Review text stays out of the transcript and the provider request. This control applies to the patch tool. It does not sandbox the local Python interpreter or commands.

## Plugin review

Starting the native host preserves the installed catalog and leaves new folders
uninstalled. A regular main window with `hello.plugin_review` can use these
operations. Each sends the current `chat_id` and a fresh `request_id`.

- Use `extension-v2:review` to inspect installed versions and their activation
  and pin information. This read does not scan local folders.
- Use `extension-v2:sources` only on request to inspect candidate folders in
  the profile's `config/plugins`. Send `extension-v2:install-reviewed` for one
  reviewed item. Installation leaves that version disabled and preserves any
  existing active version.
- To change activation, read the installed inventory again. Send
  `extension-v2:confirm` with the chosen `action` of `enable` or `disable`.

For either decision echo the exact `item` and `review_id` and include a
boolean `approved`. A negative answer discards the review. An approval
expires within two minutes and can be used once on its originating socket.
If the source, installed version or pins change, read the inventory again
before deciding.

The operator routes `extension-v2:package`, `pin`, `dev-mount`, `set-enabled` and `rescan` also require review. Send the desired operation and options with `preview: true`. Check the returned `item`, including the proposed action, activation choice, package ID, version and digest.

- For `set-enabled`, supply an explicit boolean `enabled`.
- For `package`, an install defaults to activation. Set `activate: false` in the install preview to leave the package disabled. An update requires activation.
- A rescan lists the exact static sources and proposed activations. Each installation commits separately. If the catalog changes or the scan stops, check which packages were installed before reviewing another scan. Use individual package review for sources that require builds.

To decide, send the same operation with only `chat_id`, a fresh `request_id`, the returned `review_id`, the unchanged `item` and a boolean `approved`. The host verifies the workspace, catalog and package again before applying a change or submitting a job.

An accepted package job can still fail before installation. Check its status by repeating the original preview with the same `idempotency_key` (the preview request ID by default). A matching `receipt` is read-only and grants no new decision.

Older clients that submit these changes directly must use the preview and decision sequence. The host leaves queued native package jobs without a reviewed request unclaimed. Check prior work before starting a new review.

On a regular main window with `hello.plugin_queue`, send
`extension-v2:review-queued` to inspect pending Python package requests
for the current chat. The response lists up to 32 eligible requests
that have never started. The digest identifies the work record. The host
does not read or hash the package files. An empty list cannot rule out
other work. Check `more` and the stopped profile's ownership report.

To cancel one request, send `extension-v2:cancel-queued` with the current
`chat_id`, a fresh `request_id`, the unchanged `review_id` and `item`,
and `approved: true`. Each plugin review replaces the previous one.
The host checks the selected record again before recording cancellation.
Look for the matching receipt with `cancelled: true`. If the connection
closes, refresh before deciding what to do. The installed catalog and
other queued requests remain unchanged.
