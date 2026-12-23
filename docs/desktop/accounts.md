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

Open **Settings → Accounts → Provider API keys** and search for a built-in provider. If the control is disabled, check **Credential access** for model providers and reopen the app after saving. Only providers with a verified built-in address and editable key storage appear.

Select **Add API key…** and check the full destination. Chats using that provider can send requests and the saved key there, which may incur charges. Saving keeps your current model selection and makes no test request.

With one saved key, **Replace key…** changes that key and **Add another key…** keeps both. With multiple keys, use the displayed key ID to choose which one to remove. Removal applies to this profile. To revoke a key at the provider, use the provider’s own controls. If the confirmation is missing, refresh Accounts and check the current IDs before making any further change.

## Add a custom model endpoint

Open **Settings → Accounts → Custom endpoints** and choose **New endpoint**. Enter a name, the base URL of an OpenAI Chat Completions server and the exact primary model ID. Leave the context window blank to use the default. Use HTTPS or an HTTP loopback IP such as `http://127.0.0.1:8080/v1`. Omit a trailing slash, credentials, query and fragment.

Choose **Review endpoint…** and check the address before saving. This saves the destination without a key, leaves discovery off and keeps the current default. If the server requires a key, enable model credential access for this profile, then choose **Add key…** for that exact address. Only trust a local address if you control the service listening there. Requests using the saved key may incur charges.

An edit keeps the address, saved key, other model IDs and discovery setting. Add a separate endpoint to change the address. Endpoints in use by a chat, default or fallback cannot be edited or removed. Clear the key before removing an endpoint. Other protocols and multi-key configurations are read-only here. If a save is unconfirmed, check the refreshed list before trying again.

## Connect a subscription

Open **Settings → Accounts** in the native app. MiniMax Global, MiniMax China and OpenAI Codex have separate sign-ins. Each applies to chats using that provider in the current profile. The Codex device flow leaves your existing Codex CLI account alone. The host enables the controls when credential storage is available for the provider.

Choose **Connect…** and review the provider before selecting **Request code**. Open the displayed address yourself, check the one-time code and keep the panel open until sign-in finishes. Canceling, leaving Accounts or closing Settings dismisses the code and asks the host to cancel. After a lost connection, refresh the account status before trying again. **Disconnect…** requires separate confirmation and removes the saved sign-in for that provider from this profile.

### OpenCode Go Workspace

When the host supports workspace sign-in and model credential access is enabled, choose **OpenCode Go Workspace → Connect…**. Review the destination and choose **Request code**. Open the displayed OpenCode Console address yourself, verify the code and select the workspace you want to use. Signing in again replaces the workspace sign-in saved in this profile. CLI accounts and API keys stay separate.

You can select supported workspace models for an individual chat. A saved sign-in may have no eligible models. **Disconnect workspace** removes the local sign-in and asks OpenCode to revoke the token. If revocation is unconfirmed, check the workspace in OpenCode Console.

### Google AI on Unix source builds

**Google AI (Antigravity)** appears only when the source host has an explicitly configured OAuth client and allows sign-in for this profile. Bundled builds omit these controls. In **Settings → Accounts**, review the client ID and requested access. Free-tier enrollment is optional and starts unchecked each time. Only enable it if you want Google to enroll an eligible account. Closing the window can’t reverse an enrollment that Google has already accepted.

Choose **Get private sign-in link**, open it yourself on this computer and keep the app open to receive Google’s reply. The link expires within ten minutes. Keep it private. If sign-in is interrupted after requesting enrollment, check your account before trying again.

After sign-in, **Check Google AI…** lets you review a separate request for a model list. This may refresh the saved sign-in. Choose a supported model for a chat separately. **Disconnect Google AI** removes this profile’s local sign-in. Manage account permissions and enrollment at Google.

### Personal xAI sign-in

When running the desktop from source, **Settings → Accounts** also shows xAI if the host allows a personal subscription and this profile has credential storage. This sign-in is for personal use only. Packaged builds omit this control.

Review how this profile uses the subscription and any saved API key. Choose **Get my personal sign-in link** and open the entire private link yourself in a browser on the same computer. Keep the panel open while you finish. The link expires within five minutes. Closing the panel requests cancellation.

Disconnecting removes the subscription sign-in. When the current policy allows a saved API key to take over, **Disconnect and allow API key** confirms that future xAI requests may incur charges.

Google AI and OpenCode Go Workspace model choices apply to one chat. If the signed-in account changes while the picker is open, refresh the list and select the model again. Favorites retain the model name and provider only.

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
