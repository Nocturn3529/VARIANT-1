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

The authenticated main window can list custom endpoints with `cloud:custom-endpoints:list`. Use `cloud:custom-endpoint:validate` for an offline check before saving. Set `discover_models: true` on the endpoint only for an explicit network probe. The host bounds the response and rejects redirects. Discovery leaves the active credential position unchanged. Saving and activating are separate operations.

### First launch and credential storage

On first launch the native host creates missing model, tools and messaging configuration files. It preserves existing files and pinned routes. Model and service credential access start disabled. In the main window, open Accounts and review the two permissions independently. Saving a choice takes effect on the next launch. Disabling both keeps the key and stored credentials. Opening the panel never creates a key or contacts a provider.

The authenticated main connection can request `credentials:access:get` with a fresh `request_id`. The reply distinguishes current and saved permissions. An approved `credentials:access:set` includes `request_id`, the exact `expected_revision`, a mode of `create`, `use_existing` or `disable`, the two booleans `models` and `services`, and `approved: true`. Refresh after a save or a lost response. The encrypted selection in `private/credential-access` binds the key and profile location. Moving a profile, losing its key or damaging that selection can require a new review. Restore the original key before re-enabling access. A complete rollback of both key and profile can also restore an earlier permission choice.

For development, an explicit `VARIANT1_RUST_MODEL_CREDENTIALS` or `VARIANT1_RUST_SERVICE_CREDENTIALS` path overrides the saved selection and makes it read-only for that launch. On Unix use a private Fernet key owned by the current user with permissions `0600`, a single link and a trusted directory chain. Windows uses current-user DPAPI. Keep both variables unset for account-free tests. Each value must be an absolute path. Never put API keys in these variables.

To create a first key in a fresh profile, set the desired model or service credential selector to the absolute path `$VARIANT1_DATA_DIR/private/secretstore.key` and set `VARIANT1_RUST_PROVISION_CREDENTIALS=1` for that launch. Keep the selector for subsequent launches and remove the provisioning flag. Back up the key securely with the profile. Provisioning refuses to replace an issued key that went missing. Restore the original key to regain access. Use the authenticated main window to manage individual credentials. A change to a credential pool leaves the model choice for each chat intact.

The host reads encrypted entries in `cloud.keys` or `cloud.credential_pools`. Each model must pass the profile support rules. A built-in remote provider uses its fixed HTTPS destination. A custom HTTPS endpoint or authenticated loopback endpoint requires an exact `base_url` binding on the credential. There is no anonymous retry, redirect, proxy or plaintext key import.

### API keys and request admission

For a built-in API key, request `config:get` in the main window and check `providers[].api_key_review`. A review binds the exact provider, fixed HTTPS destination, current key pool and revision to this host process. The user must confirm the change before the window sends `cloud:credential:apply` with the reviewed `base_url`, `expected_revision`, `expected_guard`, `provider`, `operation`, a fresh `request_id` and `approved: true`. Use `set` with a key to create or replace a single entry, `add` with a key to append to an existing pool, `remove` with an exact credential ID to remove one of several entries, or `clear` to remove the last key. Read the current configuration again after a refusal, disconnect or uncertain reply. Saving a key makes no provider request.

With the model credential store selected, the main window can request MiniMax device sign-in for `minimax-oauth` or `minimax-oauth-cn`. The operator chooses the region and opens the displayed HTTPS address to enter the short-lived code. The host never opens a browser. Use a fresh `request_id` for `cloud:oauth:start`. Cancel from the same window using the pending request ID. For replacement or `cloud:oauth:disconnect`, include the current `expected_revision`. The separate API-key providers keep their own accounts. Tests use synthetic grants and loopback servers. Live provider sign-in has not been tested.

At admission the host binds each turn to the selected provider, model, account and endpoint. A refresh for the same MiniMax login can renew its credentials during an admitted interactive request or an explicit listing. Opening the picker sends no refresh request. A change to the selected account while waiting for a reply blocks further output and tool execution from that response. A change to an unrelated account leaves the selected route usable. A session can retain an explicitly discovered model across restart while its stored selection and provider settings still match.

### Device sign-in and subscriptions

The main window also supports device sign-in for `openai-codex`. The operator opens the displayed address and enters the one-time code. The host uses its selected credential store and never imports CLI credentials. An encrypted continuation returned with a tool call stays in memory for that generation. The host leaves it out of the transcript and public summaries.

When running from source, the main window can offer personal xAI sign-in through the selected encrypted store. The owner reviews the subscription policy and opens the private link manually on the same computer. Only the requesting window can finish or cancel the pending flow. The link expires within five minutes. Disconnecting requires a separate acknowledgement if a stored paid key can take over. Packaged hosts omit this sign-in flow.

With a personal xAI subscription already saved in the selected VARIANT-1 credential store, a qualified subscription route uses the xAI Responses transport. The host checks the account and its billing policy before refreshing a due credential. The separate paid API-key route requires an enabled key and a policy that permits it. Opening the provider picker does not refresh credentials. The host does not read a CLI account.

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
