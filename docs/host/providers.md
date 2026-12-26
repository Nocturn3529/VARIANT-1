# Model selection and provider credentials

[Host guide](../NATIVE_HOST.md) · [Credentials, subscriptions and endpoints](../desktop/accounts.md)

## Model selection and credentials

When the main window receives `local_default_guard: true` in `model:options`, use the exact nonempty `local_model` from the reviewed list as `expected_local_model` on a local `mode:set` with `scope: "default"`. Omit `model`. This operation selects the current local model for future chats and never loads a file. If another window changes the model first, the host rejects the write with `local_model_changed`. Refresh the list and let the user choose again. Older clients that omit the field continue to select whichever model is current when the host receives the request.

By default, native mode accepts qualified endpoints on explicit loopback addresses. Supported transports include OpenAI Chat, OpenAI Responses, Anthropic Messages and Gemini. The fixtures in [test_rust_host.py](../../worker/tests/host/test_host.py) and [test_native_host_providers.py](../../worker/tests/integrations/test_native_host_providers.py) show the model entries and trusted-local support matrix. Built-in provider fixtures use explicit loopback overrides and `synthetic_auth: true` with a fixed test credential.

### Check a local provider

For the built-in desktop providers, the main window sends `cloud:provider:check` with the canonical `provider`, a fresh `request_id` and `check_desktop: true`. A saved LM Studio key requires separate approval. Show the fixed destination `http://127.0.0.1:1234/v1` and add `use_saved_key: true` and the current `credential_revision_by_provider.lmstudio` as `expected_revision`. A keyed listing and subsequent requests use the same HTTP/1.1 connection. A new connection needs another explicit check, even at the same address. The Python host also requires this approval for a saved key. Keep just one usable LM Studio credential in that profile.

Ollama Desktop Cloud, Hermes and keyless LM Studio requests verify the selected model on the connection carrying each prompt. This check does not establish the identity of the application that first accepted the connection. Verify the local server before approving access. A failed check stops that request.

### Defaults and reasoning

Changing the default affects future chats and sends no prompt. Existing chats keep their pinned models. When a chat changes models, the host checks the target context limit before changing the saved route. A chat that fits sends no preparation request. A longer chat may require one billed summary request to its current model. That call has no tools or replay context. If the current route is unavailable, the summary fails, or the target still cannot fit the chat, the switch is rejected. Read the correlated `session:settings:ack` and refresh the saved route if the connection closes during preparation. Never automatically repeat the action. Run the native desktop fixture with `--catalog --manage --relaunch` to check search, favorites, recent models, the saved default and separate routes across a restart.

To change reasoning on the current model, the main window sends `reasoning:effort:set` with the chat `id`, a fresh `request_id` and a supported `effort`. Wait for the matching `session:settings:ack`. Changing effort preserves the last measured input. A model switch clears that measurement. In `chat:context`, distinguish the provider's latest input and cached token counts from the estimated next request. The breakdown across messages, tools and other input is approximate.

The authenticated main window can list custom endpoints with `cloud:custom-endpoints:list`. Use `cloud:custom-endpoint:validate` for an offline check before saving. Set `discover_models: true` on the endpoint only for an explicit network probe. The host bounds the response and rejects redirects. Discovery leaves the active credential position unchanged. The reviewed endpoint editor advertises `endpoint_options`. Supply `options.discover_models` on create or edit and `options.provider_id` on create. An empty ID requests automatic naming. A specified ID must be unused and start with `custom-`. Use `activate` with the saved ID and address, or `create_default` or `edit_default` after explicit review of a combined change. The host verifies the selected default before publishing the configuration.

For an anonymous draft probe, use `draft: true`, `approved: true`, the current `expected_revision` and a fresh `request_id`. The `endpoint` must contain only `name`, `base_url` and `discover_models: true`. No key is accepted or looked up.

For a saved endpoint with `guarded_discovery: true`, show the user the exact model-list URL and whether the host will include a saved key. On approval, send `cloud:custom-endpoint:validate` with a fresh `request_id`, `approved: true`, the reviewed `expected_revision` and an `endpoint` containing only the reviewed `id`, `base_url`, `name`, `model` and `discover_models: true`. Use the same main connection that obtained the review. The host checks the saved destination and revision before making the request. A keyless check is available only over HTTP to a loopback IP. A keyed check uses a single stored key. Never include a key in the request from the desktop.

### First launch and credential storage

On first launch the native host creates missing model, tools and messaging configuration files. It preserves existing files and pinned routes. Model and service credential access start disabled. In the main window, open Accounts and review the two permissions independently. Saving a choice takes effect on the next launch. Disabling both keeps the key and stored credentials. Opening the panel never creates a key or contacts a provider.

The authenticated main connection can request `credentials:access:get` with a fresh `request_id`. The reply distinguishes current and saved permissions. An approved `credentials:access:set` includes `request_id`, the exact `expected_revision`, a mode of `create`, `use_existing` or `disable`, the two booleans `models` and `services`, and `approved: true`. Refresh after a save or a lost response. The encrypted selection in `private/credential-access` binds the key and profile location. Moving a profile, losing its key or damaging that selection can require a new review. Restore the original key before re-enabling access. A complete rollback of both key and profile can also restore an earlier permission choice.

For development, an explicit `VARIANT1_RUST_MODEL_CREDENTIALS` or `VARIANT1_RUST_SERVICE_CREDENTIALS` path overrides the saved selection and makes it read-only for that launch. On Unix use a private Fernet key owned by the current user with permissions `0600`, a single link and a trusted directory chain. Windows uses current-user DPAPI. Keep both variables unset for account-free tests. Each value must be an absolute path. Never put API keys in these variables.

To create a first key in a fresh profile, set the desired model or service credential selector to the absolute path `$VARIANT1_DATA_DIR/private/secretstore.key` and set `VARIANT1_RUST_PROVISION_CREDENTIALS=1` for that launch. Keep the selector for subsequent launches and remove the provisioning flag. Back up the key securely with the profile. Provisioning refuses to replace an issued key that went missing. Restore the original key to regain access. Use the authenticated main window to manage individual credentials. A change to a credential pool leaves the model choice for each chat intact.

The host reads encrypted entries in `cloud.keys` or `cloud.credential_pools`. Each model must pass the profile support rules. A built-in remote provider uses its fixed HTTPS destination. A custom HTTPS endpoint or authenticated loopback endpoint requires an exact `base_url` binding on the credential. There is no anonymous retry, redirect, proxy or plaintext key import.

### API keys and request admission

For a built-in API key, request `config:get` in the main window and check `providers[].api_key_review`. A review binds the exact provider, fixed HTTPS destination, current key pool and revision to this host process. The user must confirm the change before the window sends `cloud:credential:apply` with the reviewed `base_url`, `expected_revision`, `expected_guard`, `provider`, `operation`, a fresh `request_id` and `approved: true`. Use `set` with a key to create or replace a single entry, `add` with a key to append to an existing pool, `remove` with an exact credential ID to remove one of several entries, or `clear` to remove the last key. Read the current configuration again after a refusal, disconnect or uncertain reply. Saving a key makes no provider request.

When `api_key_review.pool_controls` is true, use this review process for each change to the pool.

- `enable` takes a `credential_id` and an `enabled` boolean. Disabling a key retains its encrypted value.
- `priority` takes a `credential_id` and an integer `priority` from −10,000 to 10,000. Lower values take precedence.
- `strategy` takes `priority` or `round_robin` in the `strategy` field. When `single_key_strategy` is available, include `single_key: true` to preselect a strategy for a pool with one key. Changing strategy resets the rotation.
- `set` and `add` accept an optional `local_label` from the desktop presets. Where `custom_nickname` is available, `nickname` can instead supply a short public name. Display only the returned `reviewed_nickname` or a recognized preset alongside the key ID. Other stored labels can contain private text.

Read the pool again before another change. An unconfirmed operation may already have succeeded.

### Direct subscription access

The native desktop is a local client. An app login, a plan key, a developer API key and a connection to a desktop helper have different billing and trust boundaries. The picker distinguishes ChatGPT plan access from OpenAI API access. [Desktop setup](../desktop/accounts.md#connect-a-subscription) covers consent, cost controls and removal.

| Provider | Native route and requirements |
| --- | --- |
| ChatGPT | [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source) supports direct access for eligible users of local, open-source apps. The host requests the exact plan permission and uses the account’s returned models. Paid or remotely hosted deployments have a separate approval process. |
| OpenCode Go | [Workspace key and session ID](https://opencode.ai/docs/console/harnesses/) on the Go inference path. The reviewed [model listing](https://opencode.ai/docs/console/api/models) uses the saved key. The workspace’s overage setting controls balance spending. |
| MiniMax | Regional M Plan or API keys. The picker offers [Global](https://platform.minimax.io/docs/guides/text-generation) and [China](https://platform.minimaxi.com/docs/guides/text-generation) text models. Listing a model makes no assertion about the key’s entitlement. |
| Google AI Ultra | [Google’s pilot](https://aistudio.google.com/docs/google-ai-plan-in-other-apps) lists Hermes Agent and OpenCode among participating clients. VARIANT-1 is outside that list. A Gemini API key uses its own project billing. |
| Grok | [Grok Build OAuth](https://docs.grok.com/build/agents-window/security/oauth-applications) requires partner access and a registered app. Direct consumer-plan inference for VARIANT-1 remains unverified. The xAI API route uses independently configured paid credentials. |
| Claude | [Linked billing](https://platform.claude.com/docs/en/manage-claude/oauth-apps/linked-billing/set-up-your-app) requires an eligible API organization. Native Claude requests use the configured Anthropic API. No Claude Code process runs on this route. |
| GitHub Copilot, Nous and Qwen | No standalone subscription grant has been verified for VARIANT-1. [Copilot SDK sign-in](https://docs.github.com/en/copilot/how-tos/copilot-sdk/auth/authenticate) and [Qwen Code sign-in](https://qwenlm.github.io/qwen-code-docs/en/users/configuration/auth/) describe their own integrations. An explicitly chosen Hermes connection remains a separate local helper. |

#### ChatGPT host contract

* Start from the main window with `cloud:oauth:start`, `provider: "chatgpt"`, a fresh `request_id`, current `expected_revision` and `open_browser: false`. Include `registration_id` as an empty string for a new registration or the opaque ID for a saved one. The desktop validates the private URL and opens it only on a separate user click. `cloud:oauth:cancel` takes the same provider and request ID.
* Follow [OpenAI’s registration protocol](https://developers.openai.com/siwc/token-sharing-open-source/sign-in) using PKCE, a one-use loopback callback, nonce, state and a profile-specific installation ID. Use the issued client ID for exchange. A verified identity and the granted `chatgpt.tokens.use.direct` scope are both required. One sign-in can be active. At most 32 registrations can be retained.
* [List and stream directly](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference) through `GET https://api.openai.com/v1/models` and `POST https://api.openai.com/v1/responses`. Preserve server order, show public model labels and send the corresponding slugs. Require `stream: true` and `store: false`. A failed stream stops the request. [Usage limits and temporary failures](https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery) produce different guidance. There is no automatic retry through an API key.
* `cloud:provider:check` takes `provider`, `request_id` and `expected_revision`. Opening the picker alone starts no network request. The host verifies the saved grant, identity and model listing before making the account available. A successful refresh of the same identity preserves existing chat ownership.
* For account-scoped choices, include the returned `account_binding` as `expected_account_binding` with `mode:set` and `scope: "session"`. An effort edit on an existing choice uses `reasoning:effort:set` and the same binding. It cannot switch accounts. Refresh model choices after any account or listing change. Do not persist the binding in chat history or favorites.
* A reviewed `cloud:oauth:disconnect` takes provider, request ID and expected revision. When the host reports `local_removal_only: true` for a damaged grant, require a new local-only confirmation with that field. The host never presents that credential for revocation. A normal removal with `revoked: false` leaves remote revocation unconfirmed.

#### Plan keys and migration

OpenCode Go discovery uses `cloud:provider:check` with `provider: "opencode-go"`, a fresh `request_id`, `expected_revision` and `expected_guard` from the current key review. The fixed destination is `https://opencode.ai/inference/go/v1/models`. Chat requests carry an opaque `x-opencode-session`. Credentials bound to the former `/zen/go/v1` path or missing a destination need replacement. Only chat models enter the picker. MiniMax suggests supported text models for the reviewed region and respects explicit model restrictions.

The legacy `openai-codex`, `opencode-go-workspace`, `minimax-oauth`, `minimax-oauth-cn`, `google-antigravity-native` and personal xAI OAuth records are retained for local disconnection. No new login or inference uses those clients. A separately configured `api_key_only` xAI account remains active. A previously dormant key requires explicit replacement before per-chat xAI API use. A profile with neither a prior grant nor a policy marker remains an ordinary API profile.

Before sending a cloud request, the host checks the outgoing payload, including earlier messages and Python results. It replaces known credentials in text with placeholders. A suspected secret in a user message blocks the request while that message remains in context. Start a new chat without it or select a local model. For a completed Python call, the host can withhold the affected historical fields without running the cell again. These checks leave local chat history intact. Keep credentials out of chat and notebook output.

## Review a custom endpoint

From the main window request `cloud:custom-endpoint:review` with a fresh `request_id`. A `cloud:custom-endpoint:reviewed` reply identifies each destination, its model, whether a chat or policy depends on it, and the operations available there. The revision belongs to that window. This read never contacts an endpoint.

Submit one `cloud:custom-endpoint:apply` per confirmation with a fresh `request_id`, the reviewed `expected_revision`, an `action` and `approved: true`.

| Action | Other fields | Effect |
| --- | --- | --- |
| `create` | `endpoint` with `name`, `base_url`, `model`, `context_length` | Saves an OpenAI Chat Completions destination with discovery off and no key. |
| `edit` | The same object with the existing `id` and unchanged URL | Changes its name, primary model or context window. Retains the other models and discovery preference. |
| `set_key` | `id`, `base_url`, `key` | Saves or replaces a single key in the selected encrypted store. |
| `clear_key` | `id`, `base_url` | Clears that endpoint's single key. |
| `remove` | `id`, `base_url` | Retires an unused, keyless endpoint. |

Use canonical HTTPS destinations or HTTP on a literal loopback address, with no trailing slash, query, user information or fragment. The host checks saved chat assignments, defaults, recovery routes and credentials again before applying a change. Switching the default is a separate action. After `cloud:custom-endpoint:applied`, rejection or a lost response, read the current list again before making another decision.
