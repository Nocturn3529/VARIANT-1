# First launch, profiles and quitting

[Desktop guide](../NATIVE_DESKTOP.md) · [Start the host and desktop](../host/startup.md)

## Try the native desktop

Follow the [source setup instructions](../host/startup.md#launch-the-native-development-app), then run `cargo native --check` from the checkout root. This checks the worker and builds the desktop and host without opening a profile. Use `cargo native`, `npm start` or `npm run dev` to launch. Unless you supply a profile path, the app uses its dedicated native profile.

To try an existing profile, quit the app that owns it, [make a copy](../host/trials.md#create-a-trial-copy) and [verify it](../host/trials.md#check-a-copy-before-a-trial). Keep the copy outside the checkout and separate from regular app profiles. Use `cargo native --trial-profile "/absolute/path/to/copy"` for [each trial launch](../host/trials.md#open-a-copy-with-background-work-paused). A regular launch can start scheduled work.

The connected trial window shows **Trial profile · Background jobs paused**. The copy is writable. Check the selected model, project and tool access before sending a message. Explicit actions can still contact a provider or change files. Disconnecting clears the strip.

**Leaving a trial.** Quit the desktop before switching profiles. Keep both
profiles and [compare history and receipts](#compare-an-original-profile-and-a-trial)
while both are stopped. Check which messages or actions already went through.
The trial does not merge into the original. Use the original installation
separately if you need to reopen older data.

### Compare an original profile and a trial

Quit both apps and stop any hosts using either folder. From the checkout, run `cargo native --compare-profiles`. For an installed build, run the desktop executable with `--compare-profiles` as its only argument. The comparison window opens without starting a chat or reading either profile.

Choose **Installed Electron** for the installed app’s data folder or **Standalone** for a separate profile. When running from source, **Development checkout** uses the checkout as the original. Enter the full local paths to the original and trial folders or select **Choose…** beside a field. On [Windows and Linux](workspace.md#select-a-folder-on-windows-or-linux), open a starting folder and choose **Use folder**.

Select **Compare** to [check history and receipts](../host/trials.md#compare-chat-history-after-a-trial) and test upgrades on temporary copies. For a deeper check, first select **Verify saved file contents**. This option starts unchecked and resets if you change either folder or the original profile type. It reads indexed files in both profiles to check their sizes and SHA-256 hashes, which can take longer. **Cancel** stops the check.

Read each profile’s warnings. **Retained** counts records from the original that the check verified in the trial. **Extra in trial** counts records absent from the current original. The check cannot tell you when an extra record was created or confirm delivery. A successful comparison leaves both profiles separate. Check again after either profile changes.

With file verification enabled, **Saved file contents** shows how many unique files and bytes the check verified in each profile using the indexes after a simulated upgrade. An empty file still counts. A missing index is reported separately. If the original had an index, the table below compares file and access records as they were stored before the upgrade. Their counts can differ from the unique file counts. The [offline command with `--verify-artifacts`](../host/profiles.md#inspect-a-stopped-profile) runs the same file check.

**Jobs to review** shows tasks that may belong to the previous host or have an uncertain owner. The counts come from a recovery simulation for each profile. Each job appears in one category for that profile. A first attempt has yet to start, a continuation keeps an existing attempt and a retry starts a later one. All three can include jobs scheduled for the future. Held jobs include paused, busy or blocked work.

The comparison starts no jobs. A profile with no reported counts may still have other queued work. Check readiness and delivery separately before resuming work in either app.

## Set up a model

Choose **Continue setup** beside the **+** button in the composer to open the welcome dialog. You can choose **Set up later** and return with the same draft. Choose **On this Mac** (or **On this computer**) to use a local model or an existing server. Choose **With a cloud provider** to open account setup. You can return to **Settings → Get started** from the main window at any time. In a narrow window, use the menu at the top of Settings to switch sections.

- For a provider account, choose **Open Accounts**. Review **Credential access → Model providers** and restart the app if you change access. Sign in or save a key in this profile. The guide does not import sign-ins from other apps.
- For a model on this computer, choose **Browse local models**. Check llama.cpp under **Engine…**. To add a model, put a supported GGUF file in this profile’s `models/user` folder, refresh the list and load the model.
- For a server already configured in the profile, choose **Review existing server**. This reads the saved settings without contacting the server. Connecting the current chat requires a separate confirmation.
- Choose **Open model picker** to select a model for the current chat. Dock a detached chat first.

Opening the guide uses the current chat’s model information. It does not sign in, download a model, change defaults or send your draft.

### Find a setting

Choose the magnifying glass or press **Command-F** on macOS or **Ctrl-F** on Windows and Linux while Settings is open. Type a page name or a term such as **API keys**, **prewarm** or **motion**. **Enter** opens the first available match. **Escape** returns to the current page. Finish edits and pending changes before searching.

Under **General**, select a preview to change the new chat canvas. **Ridgeline** follows local time through dawn, daylight, dusk and night. It’s the default when you haven’t saved a canvas choice. Choose **Comfortable** or **Compact** for interface density and **System default** or **Reduced** for motion. Settings tells you when a change applies only to the current launch.

Launching the desktop again with the same profile and host mode asks the existing main window to come forward. Your operating system decides whether it gets focus. The second launch sends no arguments or chat input and starts no additional host. If the profile is open in another mode, quit the first app before switching modes. If the window does not respond, check the existing app before trying again.

## Closing the app

On macOS and Windows, turn on the shortcut for this launch under **Settings → General → Desktop** in a regular native profile. Use **V1** in the Mac menu bar or the VARIANT-1 icon in the Windows notification area. **Show VARIANT-1** restores the main window. **Settings** and **Live Logs** open their pages when no edit or decision needs attention. **Quit VARIANT-1** uses the same checks as closing the window.

**Live Logs** and the [Log monitor](activity.md#use-the-footer) share the last 128 events from the regular main window in memory. Times start at the first connection. Entries mark events such as opening a chat, refreshing the model list, starting a reply, receiving its first text and finishing a tool call. **Copy summary** copies only the times and fixed labels. **Clear list** clears both views. Chat contents, tool output, credentials and server log text stay out of the summary.

Closing the main window or using the quit shortcut checks for unsent drafts, open edits and pending work across chat windows. Supported native hosts also report activity across the profile. Earlier hosts without activity reports relied on local checks. An idle app closes without a prompt.

If work is present or the activity check fails, choose **Keep working**, **Minimize** or explicitly quit. Minimizing leaves the app running. Quitting discards unsaved work and can interrupt tasks. Requests already sent can still take effect. Wait for file operations to finish before quitting. A forced exit can bypass this check. Closing a detached chat window docks that chat.

On macOS, **Quit** from the application menu, Command-Q and **Quit**
from the Dock use the same review. An unanswered settings change can still
take effect after you close its panel. If the desktop cannot confirm the
result, check the saved value before sending another change.

### Choose how the Mac app starts

The app normally starts with a window. In a regular Mac app bundle using its standard profile, go to **Settings → General → Startup** and choose **Read startup settings**. Review each change before confirming it.

- **Open at login…** requests registration for this app on macOS 13 or later. Check **System Settings → General → Login Items** if approval is required, then choose **Refresh startup settings**. **Remove from login items…** leaves the current session running.
- **Start hidden…** starts future launches of this copy in the menu bar. The host still runs and enabled schedules can run. Use **V1 → Show VARIANT-1** to bring back the window. **Start with window…** restores the visible startup choice. Changing window visibility leaves the login setting alone.

### Check the version

**Settings → Application → About** shows the version reported by the host and the location of your profile. On a regular native profile, **Check for updates** asks GitHub for the latest stable release. This check runs only when you choose it. Installation is manual.

In the main macOS window, **Reveal in Finder** can show the profile, configuration, logs, models and plugin folders. Only existing, verified folders are available. Some profiles keep events in memory and have no logs folder.

Use **Copy release page address** or, on macOS, **Open releases in browser** to review available builds. Check which desktop a release contains. Opening the page does not download or install an update.

## Check this profile

Open **Settings → Application → Diagnostics** in the main window and choose **Run checks**. You can also start these checks from **About → Run full health check**. The system health summary shows the host connection, default model, current session and scheduler status. The profile and model runtime reports list findings and suggested fixes. The checks read local settings without contacting providers, starting services or changing the profile. After making a change, choose **Run checks** again to update the reports.
