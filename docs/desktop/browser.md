# Browser choices and controls

[Desktop guide](../NATIVE_DESKTOP.md) · [Inline files and browser sessions](../host/browser.md)

- [Review links in replies](#review-links-in-replies)
- [Browse in a macOS chat](#browse-in-a-macos-chat)
- [Move Browser to a separate Mac window](#move-browser-to-a-separate-mac-window)
- [Check page diagnostics on Mac](#check-page-diagnostics-on-mac)
- [Browse in a Windows chat](#browse-in-a-windows-chat)
- [Choose a browser on Windows or Linux](#choose-a-browser-on-windows-or-linux)
- [Choose a browser on macOS](#choose-a-browser-on-macos)

## Review links in replies

In a completed, formatted reply, choose **Review links…** beside **Copy response**. Read the full address, including the host, path and query. A link’s label can differ from its destination. Use **Previous** and **Next** to step through the first 16 distinct HTTP or HTTPS addresses the desktop recognizes.

Choose **Copy address** or **Cancel**. On macOS, **Open in browser** hands that address to your default browser, which may already be signed in. Reviewing a link does not visit the site. Streaming replies, source view, code blocks and file previews have no link action. **Copy response** still copies the original text.

## Browse in a macOS chat

Choose **View → Browser** or press **⇧⌘L**. Press Enter or **Go** to visit an address. Explicit HTTP and HTTPS schemes are preserved. A bare `localhost:5173`, `127.0.0.1:8000/path` or `[::1]:8080` uses HTTP. Other bare domains use HTTPS. For a single-word intranet host, include the scheme.

For a query, choose **Search the web** to send the address field’s text to Google. Typing, pasting or pressing Enter on a query never starts a web search. **Find in page** searches only the open page. Use **+** beside the tabs or in the toolbar for a new tab and **×** to close one. After a restart, select **Go** to load a saved address. Site sign-ins end when you quit.

If an address fails to load, the tab shows the reason and keeps the last confirmed address. **Retry** is available for addresses you submitted yourself. A newer edit takes precedence. Use Back, Forward and Reload for the page already open. During a load, the line below the address follows WebKit’s progress estimate. **Stop loading** cancels a navigation you started.

Choose **Page outline** in the toolbar to list headings and links from the current page. Filter the list, then choose a row to scroll to that element. A link stays on the page until you click the link itself. The outline reads up to 4,096 elements in the current document, lists up to 48 visible headings and 48 visible links, and expires after a minute. It stays local to this tab. Choose **Refresh** in the outline if the page changes.

**⌘-click** a regular link on the main page to review its address when WebKit offers that action. Choose **Open in new tab**, **Copy link** or **Cancel**. The choice expires after 20 seconds and is tied to that page and chat. Forms, downloads, frames and requests for new windows keep their own handling. Right-click still uses WebKit’s menu.

In a narrow pane, the tools wrap below the address. **Copy URL** copies the current address, or `about:blank` on a new empty tab. The window with a **+** beside a loaded address controls one [pop-up](#choose-a-browser-on-macos).

**Automatic** uses the available space. Scroll inside the page as usual. To preview a fixed size, select **Automatic** and choose **800 × 480** (Compact), **Desktop** (1280 × 720), **Tablet** (1024 × 768) or **Mobile** (390 × 844). The page scales down to fit. Click the dimensions to enter a custom width and height from 240 to 2,560 pixels. Choose **Swap** to switch orientation and **Set** to apply it to this tab. This changes the WebKit viewport and page zoom. It does not emulate device hardware or change the user agent. Choose **Expand** for more room, **Restore** to return to the previous layout or **Auto** in the size picker to reset the preview.

To share an image, keep the loaded page and chat visible, choose **Capture visible tab…**, check the preview and select **Add to draft**. Changing the page, viewport, tab or chat can invalidate a pending capture. Review the draft before sending.

When you start a download from the main page, check the source and choose **Save…** or **Cancel**. Choose a new local file outside the app and its profile. The limit is 256 MiB. Existing files are never replaced. Stay on the same page until the transfer finishes. The file stays on your Mac.

Select the download count to see up to eight recent results in that tab. The list shows suggested filenames and reports the saved size on success. **Done** dismisses a notice. **Clear** clears the list and leaves saved files alone. Closing the tab forgets the list. The desktop does not send this history to the chat.

## Move Browser to a separate Mac window

Select **Pop out browser** at the right of the tab strip, next to **Minimize browser**. You can start with a blank tab or a page you opened yourself. Close any child pop-up and finish pending link or download reviews first. Agent-created tabs cannot be popped out.

The separate VARIANT-1 window has the same tabs, address bar, navigation, capture, diagnostics and viewport controls. The live page keeps its history, form state and private chat session. You can switch tabs or create another one in that window. Use **Pin** to keep the window on top. Select **Pin** again to undo it.

Choose **Dock**, press **⌘W** in the separate window or close the window to return Browser to the workbench. Closing a tab with **×** discards that page. Changing chats or starting browser work for the chat can also return the panel to the workbench. Moving a page ends any active Web Inspector access.

## Check page diagnostics on Mac

Select **Browser console and diagnostics** in the toolbar. The panel keeps the last 24 page events and samples while open. On a page you opened, **Sample** reads the viewport size, page timings and a summary of up to 512 buffered resource entries once. The HTTP error count covers only responses for which WebKit reported a status. Missing values can reflect site or WebKit restrictions.

Choose **Draft…** to preview the local report, then **Add to draft** within 30 seconds. The report excludes addresses, page content and console output. Check the draft before sending. A changed page or draft cancels the review. **Clear** empties the event list. Closing the panel or switching away discards it.

For the JavaScript console, choose **Web Inspector…** in the toolbar or diagnostics panel on a supported Mac. Check the site before selecting **Allow inspection**. **Connected inspectors can read private data, run scripts and change the page.** Use this only with trusted devices. In Safari’s Develop menu, select this VARIANT-1 page and open Console. VARIANT-1 leaves the page in its own window and does not launch Safari, change Safari settings or open a debugging port.

Choose **Stop inspection** when finished. Access expires after five minutes or sooner if you navigate, close diagnostics, switch away from the tab or the chat receives browser work. Inspection is off by default. To share the local summary, end inspection first.

## Browse in a Windows chat

In the connected main window, select the globe (**Browser**) beside the other workbench controls. Enter an HTTP or HTTPS address, then press Enter or **Go**. A bare host uses HTTPS. Use **+** to open a tab, select its title to switch, and use its **×** to close it. The toolbar provides Back, Forward and Reload or Stop. Closing the pane hides its tabs. It does not grant the agent access to them.

The pane needs the [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/). Tabs within a chat share one private session. Other chats have separate cookies and site storage. Closing the last tab, deleting the chat or disconnecting ends that session. Restarting does not reopen these pages. The pane is unavailable in trial profiles and detached chat windows.

When **Save download?** appears, check the filename and site. Choose **Save…** and a new file on a local drive, or **Cancel**. Progress and cancellation stay with the originating tab. Return to that tab to check the result. **Done** dismisses the notice. The pane accepts one active transfer per tab up to 256 MiB. It refuses existing destinations and files inside the app or its profile. Closing the tab cancels an unfinished transfer.

## Choose a browser on Windows or Linux

On Windows these settings control the agent's separate managed Chromium session. They do not expose pages in the visible Browser pane.

In the main window, open **Settings → Tools → Browser** to check the current chat’s access. This page appears when the native host confirms managed browser support. **Refresh** checks the installation and the chat’s saved choice without starting a browser. If the managed browser is missing, the page reports it as unavailable.

In an idle chat, choose **Use managed browser…** and review **Allow for this chat**. This saves a choice for the current chat only. The agent can visit sites in a separate browser without a visible window. The browser starts on the next browser request with video recording off. You’ll need to approve access again after a disconnect or restart. **Back** leaves the saved choice unchanged.

With approval active, choose **Review managed tabs…** when available. Pick **Preview…** beside a site to see the visible part of its tab. Check the site, chat and image for private information before choosing **Add to draft**. You can cancel or remove the attachment before sending. The model receives the image only when you send the message. A changed tab, chat or approval requires a new review.

To end access earlier, finish the current request and choose **Revoke access…** when available. **Close tabs and revoke** closes this chat’s managed tabs and may discard unsaved page data. The saved choice and other chats stay unchanged. Refresh to check access after an uncertain result.

With the managed browser installed, `--managed-browser` opens the review and chooses **Back** on Windows and Linux. It verifies that approval is still absent after relaunch. The check uses one disposable chat and starts no browser or Python worker.

## Choose a browser on macOS

The built-in browser denies website requests for the camera and
microphone, including requests from embedded frames and pop-ups.
For a call, open the site in a browser where you can review its device
permissions. The desktop's own voice controls are separate.

In the main window, open **Settings → Tools → Browser** to check which browser this chat uses and whether it inherits the default. **Refresh** checks available browsers, verified profile copies and the chat’s tab inventory without opening a tab. **List saved recordings** checks only this chat’s recordings.

If a browser request takes time, look above the draft for **Check status** and **Settings**. Checking reads this chat’s browser state without repeating the action. A sign-in notice means a site presented a login form. Signing in on a built-in tab does not sign in a separate managed browser.

To let the visible page open one child, finish editing the address and select the window with a **+** labeled **Allow one pop-up from this page for 15 seconds**. Activate the link or select the highlighted window with a **−** to cancel. WebKit keeps automatic pop-ups disabled. The child opens inside the same tab with its chat’s private storage and can communicate with its opener. Only the main page can request it. Blank windows and HTTP or HTTPS navigation are supported. Further pop-ups, file transfers and media requests from the child are blocked. While it is open, browser commands and tab capture are unavailable for this chat. Close the pop-up or switch tabs to return. A new parent document, disconnect or hiding the pane closes it. The child is never saved as a tab. Some providers require an external browser.

If a saved external browser is unavailable, **Use built-in for this chat** changes only this chat. To change the inherited choice for all chats that follow the default, select **Set built-in as default**, review the change and choose **Change default**. This leaves explicit chat choices in place.

When the host has a verified managed browser, choose **Use managed browser…** and **Allow for this chat**. The agent can use a separate browser without a visible window. Video recording is off. The choice applies only to this chat. Approval expires when the host exits. A saved preference alone never starts the browser. With the optional Playwright runtime installed, `--managed-browser` checks approval, cancellation and the need to approve again on relaunch.

### Configure a browser for one chat

Choose **Browser options…**. The host determines which choices are available. The built-in browser is the only choice you can set as the default for new sessions. Each external choice needs its own approval in the current chat.

| Choice | What the agent can use |
| --- | --- |
| Managed browser | A persistent profile reserved for this chat. Use bundled Chromium or select a supported system installation. The host checks the executable before saving. You can show its window and, when a recorder is available, save session video. |
| Personal profile copy | An existing VARIANT-1 copy verified for the current chat and project. Select the browser and profile IDs. The copy can contain signed-in accounts. Its settings are fixed to the approved snapshot. Refresh verifies existing copies without importing a live browser profile. |
| Existing browser (CDP) | An already running browser at a loopback HTTP, HTTPS, WS or WSS debugging address. It may contain open tabs and signed-in accounts. Use a separate profile you control. Leave credentials, queries and fragments out of the address. |
| Cloud browser | A browser hosted by a supported provider. Set up the provider’s browser credential separately. Browserbase also needs a project ID. The provider can receive page contents and input, and may charge for use. |

Set command, click and navigation timeouts between 1 and 300 seconds. By default the browser dismisses page dialogs. Enabling **Accept page dialogs** can approve a website’s confirmation prompts automatically. **Allow private URLs** permits requests to private addresses and local services. A local-only host still restricts pages to loopback. The agent cannot run arbitrary JavaScript. Sites and built-in page tools can use scripts.

Choose **Review browser access…** to check the destination, window mode, video recording, dialog behavior, private URLs and timeouts. Recordings can contain credentials and private page contents. Choose **Edit options** to revise or **Confirm for this chat** to save. Replacing a connection can close the previous managed tabs. Approval ends when the host exits or the project changes. Enter the endpoint or project ID again when reviewing a saved connection. If the chat changes during review, refresh and review the current selection again.

### Review a recording

Choose **List saved recordings** to see file names, sizes and completion status. In an idle chat on a regular profile, choose **Open recording…** and confirm the file name to let the default video app read a finished WebM video. The desktop checks the native session folder, chat ownership, completion marker and file metadata again before opening. Incomplete videos and older recordings outside the native profile are list-only. If a file has changed, refresh the list.

### Trace a managed browser

Tracing is off by default. If the host supports it, open **Use managed browser…** or **Review tracing…** in an idle chat. Check **Allow one trace on my next turn** and confirm. Replacing an active managed browser closes its tabs and stops its process for this chat. A new process starts only on a later browser request. This permission expires in two minutes and applies only to your next turn. The agent still has to start the trace. Use **Disarm** before recording or **Stop and discard** during recording.

**Review the ZIP separately.** Traces can contain passwords, cookies, typed input, screenshots, request data and page content across all managed tabs in this chat. Check the size and SHA-256 before choosing **Share ZIP with code and model**. Sharing saves the ZIP as a chat artifact that remains accessible after the turn. **Discard**, dismissal, expiry, disconnection and chat changes leave an unapproved archive unshared. The isolated `--managed-trace` check opens one synthetic page, verifies a second confirmation and discards the ZIP.

### Respond to a waiting request

When an agent is waiting for an unavailable browser, a prompt appears above the composer. **Use built-in** saves the choice for this chat. **Options…** opens Settings for other choices. For a managed browser request, **Managed…** opens the quick review when supported. After the host confirms the change, choose **Retry** to continue the waiting action or **Cancel** to skip it. Cancelling after a save keeps the new browser choice. Switching chats or disconnecting ends the pending request. The desktop never retries an action on its own.

When paired with a host that supports page controls, the built-in browser can wait up to 20 seconds for a CSS selector in the current document. Back, Forward and Reload act on the requested tab and leave the visible tab selected. A select control accepts option values or labels from the observed page. A page observation returns up to 1,000 controls by default. Where available, it reports checked and selected states as booleans. Read the page again to refresh element references after navigation or a rejected action.

Selecting an agent page leaves the user's visible tab in place. WebKit supports Tab and Shift+Tab between adjacent controls, text selection in plain fields and Enter on a single-line field with a valid default submission. Page handlers run first. A click or keypress can report a new document only when WebKit confirms the navigation and that exact destination finishes loading next on the same tab. A redirect or an unrelated document change cannot confirm delivery. Check the page before repeating an uncertain input.
