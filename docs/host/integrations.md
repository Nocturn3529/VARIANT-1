# Messaging, search and peers

[Host guide](../NATIVE_HOST.md) · [Peers, services and plugins](../desktop/integrations.md)

References to Electron and the Python host describe older builds and their
saved profiles. The [current app](../NATIVE_MIGRATION.md) runs Rust services
and keeps CPython for worker tasks.

- [Opt-in services](#opt-in-services)
- [Review one messaging connection](#review-one-messaging-connection)
- [Review a local search service](#review-a-local-search-service)
- [Peer connections](#peer-connections)

## Opt-in services

Leave the following selections unset when running the offline suite.

- `VARIANT1_RUST_SERVICE_CREDENTIALS` selects an absolute private key file for speech, web search and messaging. Model access has its own selector. A new speech key is bound to its configured endpoint. A changed destination or stale key invalidates the request. An out-of-process credential change can require a restart to refresh the status display.
- Automatic speech requires `auto_tts` to be enabled at submission and still enabled when the interactive reply settles. Only the initiating live window can receive the audio. Changing chats, stopping, disconnecting or starting a new turn revokes pending output. Reconnection, child runs, queued resumes and automatic goal continuations do not trigger playback.
- A static page read through `web_search` requires a public destination. The host checks every resolved address and pins that set for the request, retries and same-origin redirects. A configured local search endpoint can still answer search queries. Its access does not extend to URLs supplied by a model. Browsers and user code have separate network policies.
- The main window can change the search provider with `web_search:set`. Use `web_search:credential:set` and `web_search:credential:clear` for dedicated search keys. Include a fresh `request_id` with each change. Changing the provider or clearing its key cancels searches using the old settings. A bare `searxng:status` returns cached information. A regular main window can request a fresh check. Trial profiles cannot probe, start or stop a search service. Automatic startup also requires an enabled SearXNG provider with a managed loopback endpoint and autostart enabled. The manager leaves external instances running.
- On a main connection that advertises `web_search_choices`, send `web_search:choices:get` to review each provider's destination and whether it uses a saved key. This read never makes a search or probes an endpoint. Send `web_search:choices:select` with a fresh request ID, the review ID, the selected provider and `confirmed: true`. The review expires after two minutes and any attempt consumes it. Changing settings, refreshing the list or leaving the chat invalidates the review. A change applies across chats and cancels active searches. It does not start a managed server.
- On native restart, a reviewed selection must still match the provider, network origin and managed startup settings. If they changed, search stays off until you review a provider. Saving a key leaves an anonymous selection anonymous. Removing a required key blocks the search. To change the access mode, disable search and review the provider again.
- After a switch back to Python, disabled search stays off. A reviewed anonymous provider ignores inherited API keys. A reviewed saved-key choice requires a dedicated web credential at its configured destination. If the credential is missing or the destination changed, check the saved account and select the provider again. An explicit provider selection in Python restores its usual credential lookup rules. Search API requests with credentials do not follow redirects.
- For service accounts use `service-settings:get`, `service-settings:set` and `service-settings:clear`. A network check requires a separate `cloud:provider:check` request. An unchecked provider has no verified result. Test with a disposable profile and a loopback endpoint.
- If `hello.service_key_review` is true, the main window can request `service-keys:get` with a fresh `request_id` and the viewed `session_id`. The reply lists editable dedicated keys for web search, model downloads and cloud browsers. Each row names its destination. Stored status describes the local record. The read never calls a provider.
- Show the exact service, provider and destination before requesting confirmation. To save or clear one profile-wide key, send `service-keys:set` or `service-keys:clear` with those three fields, the same session, a new request ID, the returned `review_id` and `confirmed:true`. Only a set includes `key`. The review expires after two minutes and is consumed by the first decision. Read again after a change or refusal. A reviewed anonymous search stays anonymous. Model downloads require their own choice of access on each request.
- To change a cloud browser key, switch any chat using that provider back to its embedded browser and confirm the remote session closed. Both settings interfaces protect keys for outstanding sessions. If a receipt is unreadable, check the provider's session inventory before recovering the original profile. Keep the original key available for cleanup.
- The source host can start messaging with `VARIANT1_RUST_MESSAGING=1` and an enabled, authorized Telegram or Discord adapter in the profile. For an individual connection in the packaged desktop, use the [per-launch review](#review-one-messaging-connection). This can contact the provider and deliver replies. The native transport uses a separate conversation per route. Telegram and Discord accept text and attachments. Messaging plugins accept text only. It never supplies the model with Python or desktop tools. Inbound ticket recovery consults committed replies without sending a second model request.
- On the native WebSocket, request `messaging:get` on a main window. Use a fresh lowercase hyphenated UUID as `client_request_id` for each read and decision. An explicit read returns `messaging:gateway` with a single-use `pairing_guard` valid for up to two minutes on that socket. Review the platform, sender, conversation and access rules. Send `messaging:pairing:approve` or `messaging:pairing:deny` with that platform, the exact string `user_id`, pending `request_id`, `expected_pairing_guard`, `confirmed: true` and a new `client_request_id`. Use `messaging:pairing:revoke` without the pending ID for an approved sender. Only the caller receives the correlation ID. After a change, rejection or lost response, refresh and review again. Revocation leaves other allow rules intact. Approval does not replay a previous message.
- Review the built-in Telegram and Discord setup fields only for a disabled, disconnected adapter. For `messaging:setup:save` with `operation: "access"`, send the reviewed adapter, `configured`, `expected_setup_guard`, a fresh `client_request_id`, `confirmed: true` and the full `access` rules. Telegram accepts an optional integer `access.poll_timeout` from 5 through 50 seconds. Omit it to keep the existing timeout. Discord uses `access.mention_only`. Check the saved rules before enabling or connecting. Token changes require a separate review. See [Review messaging access](../desktop/integrations.md#review-messaging-access).
- The built-in adapters check sender, conversation, prefix and mention policy before requesting media and check access again before delivery. Each message accepts up to eight files, each at most 40 MiB. Telegram downloads use the bot file service and Discord uses its HTTPS CDN for the original channel and attachment. Neither follows redirects.
- Incoming files stay under the profile’s `data/attachments/messaging` directory. The host verifies the file size and SHA-256 digest before each use. The selected model can receive images within the chat image budget and UTF-8 text up to 12 KiB per file. Other files receive a short notice. Later turns retain the caption and attachment labels without replaying file bytes. Treat the files and their contents as untrusted. These checks use local simulators and disposable profiles.
- An installed messaging plugin requires the same messaging and credential switches plus an enabled adapter and a grant in `VARIANT1_RUST_MESSAGING_PLUGINS`. Supply a JSON array of up to 16 objects, each specifying `adapter`, `package_id`, `package_digest` and `contribution_id`. A plugin runs installed code. Review the package and the account before granting access. A package update needs a new matching grant.
- A coding check requires a matching visible review and a recipe already registered by the host. No recipes are registered by default. A cancelled or unconfirmed recipe stops the batch.
- `desktop:status` checks availability without starting a driver. The native permission action requires the main window, a request ID and an explicit `user_initiated` confirmation. Status checks and tests do not request OS permissions.

## Review one messaging connection

A regular main window advertising `messaging_live` can review one built-in
Telegram or Discord adapter for the current launch. Trials, detached windows
and hosts already using the startup switch cannot start a connection this way.
Messaging plugins still require their separate source configuration.

- Request `messaging:live:review` with a new `client_request_id`, the `adapter`
  and an empty `bot_id`. If this is the first use and the result asks for an
  ID, check the public numeric bot ID and request another review with it.
  A previously used account with missing identity records stays offline.
- Check the bot, permissions and pending deliveries in the review. Start
  can contact the service, receive messages and attachments, run the model
  and send replies. It can resume eligible work from an earlier launch.
  An uncertain send remains on hold.
- For `messaging:live:decide`, copy the reviewed `adapter`, `bot_id`, `action`,
  `connection_id` and `review_id`. Send a fresh `client_request_id` and a
  boolean `approved` on the same connection within two minutes. The review
  works once. A changed policy, credential or pending delivery can require
  another review. The service checks the bot identity before starting work.
- A `starting` result means the connection attempt has begun. Review again
  to see its state or to stop that exact connection. Stopping cannot retract
  delivered messages or requests already in flight. Returning to Python
  leaves replies owned by the native host for native recovery.

## Review a local search service

In a regular main window, a search choices response can include `searxng_config` and `searxng_running`. To save a reviewed server edit, keep the current `provider` and include the proposed `searxng` object with `base_url` and a Boolean `autostart` in the confirmed `web_search:choices:select` request. Use a new request ID and the unexpired review ID. The reply must confirm the exact proposal. A different provider requires a separate review. A managed server must be stopped before changing its address. Automatic startup requires a managed local HTTP address and only takes effect when SearXNG is selected.

On a regular main connection advertising `searxng_review`, request
`searxng:status` with a fresh `request_id` and `passive: true` to see the
saved address and controls. A request ID alone on an older client can probe
the local service. Only ask for a live check after operator approval.

1. Send `searxng:status` with `review` set to `check`, `start` or `stop`, the
   exact `expected_base_url` and a new request ID. Inspect the returned action
   and destination. A review lasts up to two minutes.
2. Use the matching `searxng:status`, `searxng:start` or `searxng:stop` with
   that address, the returned `review_id`, a different request ID and an
   explicit `approved` boolean. Declining discards the review.
3. Match the status receipt to the original connection, action and request.
   Another service request or a change of chat invalidates a pending review.
   If the result is unclear, inspect the service again before deciding what to do.

## Peer connections

- To opt in to the peer inbox in source mode, point `VARIANT1_RUST_PEER_DISCOVERY` at a private absolute directory. The `--peer-bridge` process takes `--harness grok`, `--profile-id` and the same `--discovery-dir`. Discovery and authorization are separate from the desktop bearer token. The bridge does not wake a conversation automatically. From a main window that has opened the chat, request `peers:grok:status` to see current registrations. Detached chats must return to the main window before changing delivery. A connected row with `guarded_delivery` on the result permits an explicit change from a saved automatic wake preference to inbox only. Send `peers:grok:delivery` with the chat, request and peer IDs, the expected profile, review, connection epoch and preference revision, and both delivery modes. If confirmation is lost, refresh the view before taking another action. Install and sign in to the Grok CLI yourself.
- The source desktop can register the peer adapter for an existing Grok installation. Set `VARIANT1_RUST_GROK_EXECUTABLE` to the absolute path of a trusted executable and `VARIANT1_RUST_GROK_HOME` to a separate, existing Grok home. Also set the discovery directory above. The host ignores these setup options in a trial or installed app. Use a separate test account and home for development. The CLI receives the selected home and a minimal environment.
- When `peers:grok:status` reports `guarded_setup`, request a review with `peers:grok:setup`, the current `chat_id`, a fresh `request_id` and `review: true`. Review reads the executable and adapter files without running the CLI. Check the executable, bridge, adapter path, discovery directory and any profile change. A switch redirects future bridge connections for this Grok home. To approve within 60 seconds, send the same operation with a new request ID, the chat ID, `confirmed: true`, the returned `review_id`, `expected_profile_id` and `replace_profile_id` matching the previous profile, including an empty string on first use. The host checks the plugin list, installs the managed plugin if needed and enables it. On an unconfirmed result, inspect the installation before requesting a fresh review.
- To browse saved sessions when status reports `guarded_sessions`, request a `peers:grok:sessions` review in the current main chat. Review the executable, home and working directory. Approval within 60 seconds uses a fresh request ID, the chat ID, `confirmed: true`, the review ID and expected profile ID. Approval starts a temporary Grok leader and a client that may access the selected account. The host requests one page of up to 100 sessions, returns only IDs, titles, working directories and update times, and closes both processes. It does not open sessions or forward prompts. To read another page, include the returned opaque cursor in a new review. Changing the chat, window, workspace or executable invalidates the review.
- When status reports `guarded_launch`, use `peers:grok:launch` with a fresh request ID, the current chat ID and `review: true`. Setup must already match this profile. Omit `session_id` for a new session or choose a saved one from the latest confirmed page whose directory matches this chat. Review the account home, executable, working directory and selected session. Confirm with the same fields as a session page approval. The host rechecks a saved session before resuming it. Launch starts a Grok terminal with access to the reviewed directory and account. It does not submit a prompt. The host records the request before asking Grok to create or resume a session. If a reply is interrupted, refresh Terminal and check the session before making a new request. Closing the terminal also stops its leader.
- On Unix, `guarded_connect` allows the main window to request access to an existing Grok leader. Send `peers:grok:connect` with `review: true`, the current chat, a fresh request ID, `binding_id` equal to `session_` plus the session ID, and the row’s expected profile ID, connection epoch and review ID. Confirm the reviewed leader PID, CLI, home, workspace and session within 60 seconds using the same confirmation fields as a session page. A private client checks the leader’s roster before resuming the selected resident session. It sends no prompt. Refresh the bridge for the controller ID. To disconnect, use `disconnect: true`, the binding, current chat, a fresh request ID, expected profile, epoch and controller ID. Leaving the chat or losing the connection ends the client. The existing leader stays running.
- With `guarded_permission`, refresh `peers:grok:status` in the connected window to check `pending_permissions`. The window can review one request for up to 60 seconds. Check the complete tool details before choosing **Allow once** or **Reject once**. Approval can let Grok run the tool immediately. Send `peers:grok:permission` with `confirmed: true`, a fresh request ID, the chat, binding, permission and option IDs and the expected controller ID, connection epoch and profile ID. The receipt confirms delivery to the client. Check Grok for the outcome of the tool. The host offers no permanent permission, does not retry an uncertain response and closes the client on expiry or conflicting requests.
