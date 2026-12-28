# Credentials, subscriptions and endpoints

[Desktop guide](../NATIVE_DESKTOP.md) · [Model selection and provider credentials](../host/providers.md)

- [Choose credential access for this profile](#choose-credential-access-for-this-profile)
- [Manage provider API keys](#manage-provider-api-keys)
- [Add a custom model endpoint](#add-a-custom-model-endpoint)
- [Connect a subscription](#connect-a-subscription)
- [Set up Azure AI Foundry](#set-up-azure-ai-foundry)
- [Check Ollama Desktop Cloud](#check-ollama-desktop-cloud)
- [Check Hermes Agent](#check-hermes-agent)
- [Check LM Studio](#check-lm-studio)

## Choose credential access for this profile

Open **Settings → Accounts → Credential access** in the native main window. Compare the access in effect now with the saved choices. Select **Model providers**, **Connected services**, or both. Clear both to disable access. Select **Review changes** and check the proposed access before you save.

The host can create a key for a clean profile or use its existing key. It never imports or replaces a key through this control. Disabling access keeps the key and saved credentials. Current access lasts until you quit. Reopen VARIANT-1 to apply saved changes. Launch overrides make the controls read-only. If the host can’t verify credential storage, check that the original key and profile permissions are intact.

## Manage provider API keys

Open **Settings → Accounts → API keys** and search for a built-in provider. If the control is disabled, check **Credential access** for model providers and reopen the app after saving. Only providers with a verified built-in address and editable key storage appear.

Select **Add API key…** and check the full destination. Chats using that provider can send requests and the saved key there, which may incur charges. Saving keeps your current model selection and makes no test request.

On macOS, use **⌘V** in the masked field or select **Paste** beside it. VARIANT-1 trims spaces and line breaks around a pasted key. Check the provider and destination before saving.

With one saved key, **Replace key…** changes that key and **Add another key…** keeps both. With multiple keys, use the displayed key ID to choose which one to remove. Removal applies to this profile. To revoke a key at the provider, use the provider’s own controls. If the confirmation is missing, refresh Accounts and check the current IDs before making any further change.

Use **Get API key** where available to see the provider’s signup link. When adding or replacing a key, enter an optional public label, up to 80 characters. Keep credentials out of the label. Older hosts may offer presets only. Choose **Refresh keys** to reread the saved list. Use its ID to distinguish keys with the same label. You can disable a key without deleting it, enable it again or set its priority. Review each change separately.

You can set the selection policy with one key. With multiple keys, **Priority** tries eligible keys with lower numbers first. **Round robin** rotates among eligible keys. Changing the selection policy resets the rotation for future requests across this profile.

## Add a custom model endpoint

Open **Settings → Accounts → Custom endpoints** and choose **New endpoint**. Enter a name and the base URL of an OpenAI Chat Completions server. To choose a provider ID, use an unused `custom-` ID or leave the field blank for automatic naming. Enter the primary model ID or select a result from **Test endpoint…**. Testing a draft requests the model list without credentials and leaves the profile unchanged. Leave the context window blank to use the default. Use HTTPS or an HTTP loopback IP such as `http://127.0.0.1:8080/v1`. Omit a trailing slash, credentials, query and fragment.

Choose **Review endpoint…** and check the address before saving. **Discover models** enables catalog discovery. **Use for new chats** sets the default model for future chats. Both start off. You can also choose **Use for new chats…** on a saved endpoint and review it separately. A change to the default leaves existing chats on their selected model. If the server requires a key, enable model credential access for this profile, then choose **Add key…** for that exact address. Only trust a local address if you control the service listening there. Requests using the saved key may incur charges.

An edit keeps the address, provider ID, saved key and other model IDs. Add a separate endpoint to change the address. Endpoints in use by a chat, default or fallback cannot be edited or removed. Clear the key before removing an endpoint. Other protocols and multi-key configurations are read-only here. If a save is unconfirmed, check the refreshed list before trying again.

To check a saved server, choose **Test endpoint…** where available. Review the exact address and whether the server will receive its saved key. **Request model list** sends one `GET` to the displayed `/models` URL. An eligible local server can be checked without a key. This check sends no chat text and leaves your model selection and endpoint settings unchanged. A successful listing alone cannot confirm that the server will answer a prompt.

## Connect a subscription

Use **Settings → Accounts** in the main window. If the control is disabled, [enable Model providers](#choose-credential-access-for-this-profile), save and reopen VARIANT-1. Each connection is shared within this profile.

### ChatGPT

1. Choose **Continue with ChatGPT**. Check the app name and the sign-in and inference destinations. An existing registration can be used again with the same account. Choose **New registration** for a different account.
2. Select **Request private link**, then **Open ChatGPT sign-in**. Keep the app open on this computer. Approve only if the browser shows VARIANT-1 at `auth.openai.com` and you want to grant ongoing plan access. The link expires after five minutes. You can cancel it.
3. In the chat’s model picker, select a model under **ChatGPT plan**. These choices are specific to this chat. The separate **OpenAI API** group uses an API key with its own billing. No OpenAI key is needed for ChatGPT.
4. Use **Check…** to refresh the account’s available models without sending a prompt. Use [Manage usage](https://chatgpt.com/settings/usage) to check limits and credits. Eligible Plus and Pro users can spend plan usage or available credits. [OpenAI explains eligibility and access](https://developers.openai.com/siwc/quickstart).

To switch accounts, disconnect the current sign-in first. This removes its tokens from the profile. VARIANT-1 requests revocation when it can verify a saved grant and has a refresh token. If revocation is unconfirmed, check access in ChatGPT. An intact app registration can be reused. **Remove locally** clears a damaged sign-in without contacting OpenAI. Neither action cancels the subscription. Choose the model again in each chat after changing accounts.

### OpenCode Go and MiniMax

Use the **Plan keys** shortcuts in Accounts. Review the exact destination before saving. Saving a key sends no prompt. Only the provider can confirm what a particular key covers.

| Connection | How to use it | What can be charged |
| --- | --- | --- |
| OpenCode Go | Save a workspace key for `https://opencode.ai/inference/go`. Choose **List Go models…**, review and confirm. Pick a listed chat model. Replace or remove older keys that need review. | [Go allowance and balance](https://opencode.ai/docs/console/go/). To avoid spending workspace funds past quota, turn **Use balance** off in Console. Go Teams enables it by default. |
| MiniMax Global or China | Save an M Plan key for the corresponding region. Select a supported text model. The picker offers documented models without a live account check. | [M Plan quota and credits](https://platform.minimax.io/docs/m-plan/faq). A standard MiniMax key uses pay-as-you-go billing. VARIANT-1 cannot identify the plan by inspecting the key. |

After you save a ready Go key, Accounts offers **List Go models** as a separate confirmation. Confirming sends a saved key to OpenCode to fetch the list. It sends no chat text and keeps the selected model unchanged. Open the model picker and search for **OpenCode Go** to choose a model. A successful listing does not verify your remaining quota or confirm that a particular model will answer.

The host keeps the list in memory. If Go is missing after you restart, choose **List Go models…** in **Continue setup** or **List OpenCode Go models…** in the model picker. Both shortcuts open the review in Accounts. You can also go to **Settings → Accounts → OpenCode Go** to review the key or list again.

### Older sign-ins and other plans

Older Codex, OpenCode workspace, MiniMax OAuth, Google Antigravity and personal xAI sign-ins can be disconnected locally. Revoke any remaining access at the provider. VARIANT-1 does not reuse these sign-ins or import sign-ins from another app.

An explicitly configured xAI API account retains its own billing. Removing an old Grok sign-in leaves dormant keys off. Enabling paid xAI access afterward requires a reviewed replacement key and a model choice in each chat. Voice needs a separate service key in that case.

See [which subscriptions allow direct access](../host/providers.md#direct-subscription-access) for Google AI Ultra, Grok, Claude and other providers.

## Set up Azure AI Foundry

Open **Settings → Accounts → Azure AI Foundry → Set up Foundry…** and enter your HTTPS endpoint and deployment or model ID. Use a lowercase hostname. If the endpoint includes a path, keep its exact capitalization and omit the trailing slash. Choose **Review settings**, check both values, then select **Save settings**. This stores the destination in the current profile and leaves the default model unchanged.

If credential storage is available, select **Add API key…** and verify the full destination again before entering your key. **Save key** stores it for this profile. Chats using Foundry send their requests and the key to the saved address and may incur charges. Setup itself makes no Azure request.

**Replace API key…** and **Remove keys…** affect all saved Foundry keys in this profile. Both require a separate review. To change an existing endpoint, first switch any chats and defaults using Foundry and remove the saved Foundry keys. If a change can’t be confirmed, use **Refresh accounts** to check what was saved.

## Check Ollama Desktop Cloud

Open Ollama and sign in there. In **Settings → Accounts**, select **Check models** next to **Ollama Desktop Cloud** to request the available cloud models from Ollama on this computer. VARIANT-1 leaves that app and its credentials under your control. Opening Settings and refreshing account status are passive.

The model picker lists supported models after the check. A successful listing confirms that the app answered. Account access is checked when you use a model.

## Check Hermes Agent

Use **Settings → Accounts → Hermes Agent (Nous OAuth) → Check models** with a trusted Hermes proxy that is already running on this computer and signed in to Nous. VARIANT-1 checks the local proxy on port 8645. Your sign-in stays with Hermes.

The picker keeps the exact model ID, including any `:free` or `:paid` suffix. A Hermes selection stays on that provider. If the model is unavailable, check the proxy again or choose another model.

## Check LM Studio

In **Settings → Accounts → LM Studio**, verify that your LM Studio server owns `http://127.0.0.1:1234/v1`. The address alone cannot identify which app is listening. Opening Accounts leaves the server untouched.

Without a saved key, choose **Check models**. With a saved LM Studio key, choose **Review key use…**. Selecting **Use saved key** sends the key to that server to list models. Chats using these models also send the key and their requests to the same server. Cancel to leave the key unused. Each new check requires another review.

The picker shows exact model IDs, including quantization and instance suffixes. With a saved key, chats share the connection you approved. If LM Studio closes that connection, the host restarts or you change the credentials, refresh Accounts and review the key again. A closed connection can first become apparent when you send a message. Check the chat before resending.
