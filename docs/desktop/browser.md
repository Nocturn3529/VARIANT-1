# Browser choices and controls

[Desktop guide](../NATIVE_DESKTOP.md) · [Inline files and browser sessions](../host/browser.md)

- [Browse in a Windows chat](#browse-in-a-windows-chat)
- [Choose a browser on Windows or Linux](#choose-a-browser-on-windows-or-linux)
- [Choose a browser on macOS](#choose-a-browser-on-macos)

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

In **Settings → Browser**, check which browser this chat uses and whether it inherits the default. **Refresh** checks the chat’s tab inventory without opening a tab. **List saved recordings** shows names and sizes of completed recordings owned by this chat.

If you start an HTTP or HTTPS download from the main page of a visible built-in tab, check the source and choose **Save…**. In the macOS dialog, choose a new filename in a local folder outside the app and its profile. Cancel to decline. The limit is 256 MiB. An existing file is never replaced. Stay on the same page while the download finishes. The file stays local and is not shared with the chat. Use the main tab for downloads.

To let the visible page open one child, select the two-window button **Allow one pop-up from this page for 15 seconds** and activate the link. Select it again to cancel. WebKit keeps automatic pop-ups disabled. The child opens inside the same tab with its chat’s private storage and can communicate with its opener. Only the main page can request it. Blank windows and HTTP or HTTPS navigation are supported. Further pop-ups, file transfers and media requests from the child are blocked. While it is open, browser commands and tab capture are unavailable for this chat. Close the pop-up or switch tabs to return. A new parent document, disconnect or hiding the pane closes it. The child is never saved as a tab. Some providers require an external browser.

If a saved external browser is unavailable, **Use built-in for this chat** changes only this chat. To change the inherited choice for all chats that follow the default, select **Set built-in as default**, review the change and choose **Change default**. This leaves explicit chat choices in place.

When the host has a verified managed browser, choose **Use managed browser…** and **Allow for this chat**. The agent can use a separate browser without a visible window. Video recording is off. The choice applies only to this chat. Approval expires when the host exits. A saved preference alone never starts the browser. With the optional Playwright runtime installed, `--managed-browser` checks approval, cancellation and the need to approve again on relaunch.

Tracing is off by default. If the host supports it, open **Use managed browser…** or **Review tracing…** in an idle chat. Check **Allow one trace on my next turn** and confirm. Replacing an active managed browser closes its tabs and stops its process for this chat. A new process starts only on a later browser request. This permission expires in two minutes and applies only to your next turn. The agent still has to start the trace. Use **Disarm** before recording or **Stop and discard** during recording.

**Review the ZIP separately.** Traces can contain passwords, cookies, typed input, screenshots, request data and page content across all managed tabs in this chat. Check the size and SHA-256 before choosing **Share ZIP with code and model**. Sharing saves the ZIP as a chat artifact that remains accessible after the turn. **Discard**, dismissal, expiry, disconnection and chat changes leave an unapproved archive unshared. The isolated `--managed-trace` check opens one synthetic page, verifies a second confirmation and discards the ZIP.

When an agent is waiting for an unavailable browser, a prompt appears above the composer. **Use built-in** saves the choice for this chat. For a managed browser request, **Managed…** opens the same review when supported. After the host confirms the change, choose **Retry** to continue the waiting action or **Cancel** to skip it. Cancelling after a save keeps the new browser choice. Switching chats or disconnecting ends the pending request. The desktop never retries an action on its own.

When paired with a host that supports page controls, the built-in browser can wait up to 20 seconds for a CSS selector in the current document. Back, Forward and Reload act on the requested tab and leave the visible tab selected. A select control accepts option values or labels from the observed page. A page observation returns up to 1,000 controls by default. Where available, it reports checked and selected states as booleans. Read the page again to refresh element references after navigation or a rejected action.

Selecting an agent page leaves the user's visible tab in place. WebKit supports Tab and Shift+Tab between adjacent controls, text selection in plain fields and Enter on a single-line field with a valid default submission. Page handlers run first. A click or keypress can report a new document only when WebKit confirms the navigation and that exact destination finishes loading next on the same tab. A redirect or an unrelated document change cannot confirm delivery. Check the page before repeating an uncertain input.
