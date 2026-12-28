# Peers, services and plugins

[Desktop guide](../NATIVE_DESKTOP.md) · [Messaging, search and peers](../host/integrations.md)

- [View peers for the current chat](#view-peers-for-the-current-chat)
- [Manage service keys](#manage-service-keys)
- [Choose a web search provider](#choose-a-web-search-provider)
- [Review messaging access](#review-messaging-access)
- [Review installed plugins](#review-installed-plugins)
- [Connect an MCP server](#connect-an-mcp-server)

## View peers for the current chat

In the main window, open **Settings → Tools → Peers** to read incoming messages, newest first. **Directory** searches chats and registered external peers. Choose **History** to read the messages between the current chat and that peer, oldest first. **Back** returns to the prior page. Updates are indicated until you refresh. Reading these pages sends no peer messages.

To send a message to another native chat, choose **Directory → Message…**. For a received message, choose **Reply…** where offered. Select **Notice** or **Result**, enter the text and choose **Review message**. Verify the chat, message and any reply target before choosing **Send to peer** or **Send reply**. Delivery places the message in the other chat’s inbox. It does not interrupt a turn or send to an external peer.

Open **Sent** to inspect outgoing messages. If a send is unconfirmed, **Check receipt** looks up the original request without sending it again. A missing receipt can still mean the message arrived.

**Grok bridge** shows existing connections for this profile. The native bridge delivers messages to the inbox without waking an agent. If a connected peer still has an older agent prompt preference, choose **Review inbox only…** to check the peer, connection and revision. **Save inbox only** updates this peer across chats in the profile. Conflicting or unverified connections are read-only. Refresh after a timeout or an unconfirmed change. Nothing is installed, launched or retried automatically.

On a regular native source launch, **Review setup…** appears only when the host has enabled setup and published the bridge. Verify the Grok executable and its SHA-256, adapter directory, bridge executable, discovery directory and profile. **Install adapter**, **Repair adapter** or **Switch profile** authorizes Grok to trust and enable the adapter for future connections to that profile. Switching directs future connections from the listed previous profile to the selected one. Setup won’t start a chat or send a message. Cancel to leave the installation unchanged. The review expires after one minute or when you leave the chat. If setup is unconfirmed, inspect Grok’s installed plugins before trying again. Packaged and trial launches keep setup unavailable.

When the source host also allows reading saved sessions, choose **Saved sessions…** in **Grok bridge**. Check the profile, Grok executable, SHA-256, Grok home and working directory. **List sessions** starts a temporary helper that may access the selected Grok account. It reads up to 100 session IDs, titles, working directories and update times. It won’t open conversations or send prompts. Each page needs a separate approval within one minute. Choose **Review next page…** to continue or **Back to bridge** to close the list. Cancelling the review, changing chats or losing the connection clears the review. The app never retries a session request automatically.

If the host supports launch, use **New session…** or **Resume…** beside a saved session in this chat’s working directory. Launch requires the verified adapter for this profile. Check the executable, profile and directories, and for Resume verify the session title and ID. **Start in Terminal** or **Resume in Terminal** authorizes that launch once, within one minute. Grok may use the selected account and access local files. VARIANT-1 won’t submit a prompt or grant permissions. Open **Terminal**, choose **Refresh** and hover over a tab to match the terminal ID to the launch receipt. If launch is unconfirmed, check for a running session there before trying again.

On supported Unix source builds, **Connect…** beside a live Grok session lets you review access for the current chat. Verify the session ID, connection number, leader PID, profile, executable, SHA-256 and directories. **Connect this chat** gives the chat’s runtime access to that session. It sends no prompt, grants no permissions and leaves inbox delivery unchanged. Choose **Refresh** to check the result. To end access, choose **Disconnect…** and confirm **Disconnect this chat**. Disconnect before connecting to another session. Changing chats, transferring the chat or losing the connection also ends access. After an uncertain result, refresh before taking any further action.

To check for a tool request, choose **Refresh** in **Grok bridge**. If **Review permission…** appears beside the connected session, check the profile, session and full tool request. Choose **Reject once** or **Allow once** where offered, then confirm the selected response before the timer expires. Allowing a request lets Grok run that tool once with its existing access. **Cancel** leaves the request unanswered. A delivery receipt confirms only that the controller received your decision. Check the Grok session for the tool outcome. The app never resends a decision or grants ongoing access.

## Manage service keys

Open **Settings → Tools → Service keys** in the main window to review the current profile. If access is off, enable **Connected services** under **Models → Accounts → Credential access** and restart the app. Only editable services appear. On macOS, **Get a key** opens the service’s signup page in your browser. Pick **Add**, **Replace** or **Clear**, verify the service and destination, then confirm. Clearing a key here leaves it valid at the provider. Select **Refresh** to review another change.

Filter the list by service, provider or address. **Saved in profile** describes local storage. **No saved key** does not tell you whether anonymous access is available. Check the access setting in **Accounts**, then review how **Web search** or **Local models** will use the key.

Changing the selected web provider’s key cancels ongoing searches. A provider you chose anonymously stays anonymous until you disable and reselect it. An older provider selection may use the key on the next search. **Find models** asks separately about key use for each operation. Browser keys are separate from search keys, even at the same address. Saving a key does not open a browser or test a connection.

## Choose a web search provider

In the main window, open **Settings → Tools → Web search**. Choose **Review…** to check where searches will go, whether they use a saved key and whether managed SearXNG can start on a regular launch. Confirm **Use provider** or choose **Disable…** and confirm **Disable web search**. Either change applies to all chats and cancels searches in progress. Opening or refreshing this panel makes no search requests. Refresh after two minutes or if another window changes the settings.

Use **Edit SearXNG…** to review and save the server address without changing providers. Automatic startup is available for a managed local HTTP server on 127.0.0.1 or [::1]. It applies on a regular launch when SearXNG is the selected provider. Stop a running managed server before changing its address. Refresh the list if a review expires.

On a regular native profile, choose **SearXNG status** to read the last known state. **Refresh cached status** leaves the server untouched. Review each local action separately. **Check service** reads `/config` and may inspect a saved container. **Start service** can write private settings, start the app’s container or run the displayed local image, then read `/config`. It never pulls an image. Searches can contact external providers. **Stop service** is limited to a verified app container and can interrupt searches in other chats. These actions leave the provider and startup preferences unchanged.

## Review messaging access

In the main window, open **Settings → Tools → Messaging** to read the profile’s gateway status. **Pending** lists requests, **Paired** lists approved users, and **Policy** summarizes each platform’s allow rules and conversation limits. Opening this page starts no adapters and sends no messages.

Choose **Setup** for Telegram or Discord. **BotFather** and **Developer Portal** open the service’s bot setup pages. Disable the adapter and stop its connection before editing it. Choose **Edit sender rules…** and expand **Advanced fields** to check allowed users, the message prefix, and either the Telegram long-poll timeout (5–50 seconds) or the Discord mention requirement. Check the conversation IDs too. Choose **Review setup…**, check the full replacement rules, then choose **Save sender rules**.

Token changes require **Connected services** access and separate confirmation. Review the service addresses before saving. Clearing a token removes the local copy. It does not revoke the token at the service. Previous conversations or pairings can prevent adding a replacement. Saving leaves the adapter disabled. Refresh and review activation separately in **Policy**. Other adapter settings live in the profile’s `config/messaging.json`.

Choose **Approve…** or **Deny…** for a pending request, or **Revoke…** for a pairing. Check the exact platform, user ID and conversation before confirming. The change applies to future messages across the profile. Denying a request does not block the user. Revoking a pairing leaves other allow rules in effect. Previously rejected messages are never replayed.

In **Policy**, review a gateway, adapter or **Allow all users** change before choosing **Save policy**. Saving starts no connection. Disabling can stop a live link. Enabled settings can take effect on a later messaging-enabled launch or in an older installation that still uses the Python service. Check the listed rooms, users, pairings and prefix. Paired users bypass the user list. If rooms are listed and the user list is empty, anyone in those rooms can pass the user check even with **Allow all** off. Room limits, prefixes and Discord server mention or reply rules still apply.

Choose **Refresh** before another settings change or if a settings change is unconfirmed. Each review lasts up to two minutes. Refreshing or changing the configuration from another window ends the review. Hosts without these checks are read-only.

On a regular native launch with connection controls, choose **Read Telegram…** or **Read Discord…**. This reads local information only. A new account may ask for the bot’s public numeric ID. Enter that ID and choose **Read connection…**. Review the identity, destinations, access rules and queued work before choosing **Connect for this launch**. The app uses the saved token to check the bot ID first. A verified connection can receive attachments, run paid model requests, send replies and reconnect automatically for this profile. **Back** discards the review.

Choose the same **Read** action again to check the connection or review **Stop connection**. Starting does not confirm that the bot is connected. After an uncertain result, read the connection again before deciding what to do. Account, policy or pairing changes can end a link. Stop an ended connection before reviewing a new one. Stopping keeps the saved settings and delivery history and cannot undo work already in flight.

## Review installed plugins

Open **Settings → Tools → Plugins** in the main window of a regular native profile. Filter installed plugins and inspected packages by name, version, kind or folder. On macOS, use **Reveal in Finder** to locate the verified plugin folder. Select **Review enable…** or **Review switch…** to compare the latest installed version and SHA-256 digest with the active version. Plugins can run local code when used. Approve only versions you trust. Existing chat pins stay in place when enabling or switching.

**Review disable…** shows the active version and how many chat pins will be cleared across the profile. Installed files and developer mounts stay in place. Choose **Back** to decline a change or **Refresh** to read the current list again. Each review is valid once for up to two minutes. If a change is unconfirmed, refresh the installed list and check the active version before deciding again.

To inspect local packages, choose **Inspect folder**. Only direct folders in `config/plugins` are considered. Unsupported and ambiguous packages are skipped. Select **Review install…** and check the folder, version, digest and file totals. **Install disabled** copies one package without enabling it, launching its code or installing dependencies. Any active version stays in place. Select **Refresh** for a separate review before enabling or switching.

**Review queued requests…** checks eligible plugin requests from the previous app for the current chat. It shows up to 32 requests that have never started. Other jobs may still be queued. To cancel one, select **Review cancellation…** and check the action, package, version and job ID. The digest identifies the queued work record. Choose **Cancel queued request** or **Back**. Installed versions, activation settings and developer mounts stay unchanged. Check the queue again manually after a cancellation or lost connection. Each new review replaces the previous review.

## Connect an MCP server

In the main window, open **Settings → Tools → MCP** from the chat that will use the server. Select **Refresh servers** to see the profile’s configured servers and their status for that chat. In a trial profile, this list is read-only. To change connections, use a regular profile and finish the current turn first.

1. Give the server a unique ID. Selecting a saved server fills in its ID only. To replace its configuration, enter the full details again. Choose **Local** for an executable and enter its absolute path with one argument per line. **HTTP** and **SSE** use an HTTPS URL without sign-in details, a query or a fragment. A loopback IP address can use HTTP.
2. Use **Add credential** to name each environment variable or HTTP header. Choose a header prefix if needed. Keep secrets out of the ID, URL and arguments. Those details are part of the saved configuration.
3. Select **Review connection** and verify the server, destination and arguments. Local programs run with your account permissions. Enter values only in the masked fields, then choose **Connect**. This saves or replaces the server configuration in the profile. Only the reviewed connection in this chat receives the values. Reconnecting requires another review and fresh values.
4. To close the connection in this chat, select its server, choose **Disconnect…** and confirm **Disconnect server**. To delete the registration across the profile, choose **Remove…** and confirm **Remove from profile**.

A connection review is valid once for up to two minutes. If the review expires or another window changes the registration, select **Refresh servers**, check the current state and review the connection again. Also refresh if a change is unconfirmed. The app won’t replay it.

The `--mcp-grant` smoke test uses a loopback server and a generated value. It checks cancellation, connection, disconnect, removal and relaunch, and scans the disposable profile for the test inputs.
