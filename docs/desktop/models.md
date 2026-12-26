# Local models, servers and recipes

[Desktop guide](../NATIVE_DESKTOP.md) · [Inference, telemetry and usage](../host/inference.md)

- [Manage local models](#manage-local-models)
- [Check provider recovery](#check-provider-recovery)
- [Connect a chat to an existing server](#connect-a-chat-to-an-existing-server)
- [Run a saved recipe](#run-a-saved-recipe)

## Manage local models

To load a local model at startup, open **Settings → Models → Local models → Installed → Startup** in the main window on a regular native launch. Verify the llama.cpp executable, model and optional projector, then choose **Turn on prewarming**. This can increase startup time and memory use even if you use a cloud model. You can turn prewarming off if the files are missing. The preference takes effect on future regular launches. It leaves the current engine and your chat selections unchanged.

Open **Settings → Local models** to see installed GGUF files, available memory and the current engine state. **Refresh** checks the profile again. Select **Load…** to review the model file, its vision projector if present and any running model that will stop. **Eject…** stops the shared engine and keeps the files and selection. Each chat keeps its model choice. To change that choice, use the model picker in the chat.

Choose **Check capabilities** to see the configured tool, reasoning and vision support and context size for the current chat’s selected model. The check sends no prompt. Changing chats or models clears the result. Check again for the new selection.

The app checks the model file and running engine against the reviewed details. If either changes, refresh and review the new selection. Older hosts and externally managed engines allow browsing only.

In the main window, open **Settings → Models → Local models → Find models** to search Hugging Face. Review each search, file listing and download separately. Each request starts anonymous. Select the saved key only for the action that needs it. Choose a complete model and an optional vision projector, then check the repository, commit, file sizes and SHA-256 values where available. **Downloads → Refresh** shows progress. To stop a transfer, review **Cancel download…** and confirm the transfer ID. Downloading leaves the model unloaded.

Under **Installed**, **Remove…** is available only for eligible downloads that are no longer selected or running. Check the folder, commit, model parts, vision projector and download record. **Delete files** permanently removes the listed files. **Back** leaves them in place. Refresh before another change.

Choose **Engine…** to inspect llama.cpp. On supported platforms, select a compute backend and review the proposed install, update or repair. Confirming lets VARIANT-1 download the selected build from GitHub if needed, verify it and activate it for this profile. Any running local model will restart, which can interrupt other chats. **Back** dismisses the review without starting a job.

Expand **Installation output** to see the reported stages of the job and use **Copy log** for a local copy of its version, stages, status and progress. **Cancel installation** targets the job on screen. If you lose the connection, reopen **Engine…** and choose **Refresh** to check the outcome. The desktop never resubmits an installation or cancellation on reconnect.

## Check provider recovery

Open **Settings → Models → Provider recovery** in the main window to read this profile’s saved backup models and limits. Select **Refresh** to read them again. Additional routes for internal tasks and vision stay inactive in the native desktop.

In a regular native profile, choose **Edit** to change the order, limits or reasoning settings. To change a model’s reasoning, remove it and add it again from the current list. Use **Enter a model ID** to specify a local model or a model under a supported provider. An unlisted ID inherits default reasoning. Saving it does not make the model available or start a request. You can keep, move or remove saved entries that are no longer listed. Choose **Review changes** and check all four lists before **Save changes**. Saving affects every chat in the profile. Recovery offers still require your approval. The desktop never retries a failed request or changes providers automatically.

With suggestions on, quota and rate limits can put a provider on cooldown. One attempt leaves no backup suggestion. The saved wait limit never delays a native chat. **Refresh** discards a draft, as does leaving the editor or reaching the five-minute limit. If a save is unconfirmed, refresh before making another change.

After a failed chat request, **Backup models** shows the alternatives available at the time of failure, including in a detached chat. The desktop never switches models or resends the message automatically. To try another model, select it in the chat and compose a new message.

## Connect a chat to an existing server

In the main window, select an idle chat and open **Settings → Models → Existing server**. This reads the saved settings for MLX, vLLM, SGLang or an OpenAI-compatible server running on this computer. It requires a supported model, a literal `http://127.0.0.1:<port>` address and no API key. The app never starts or stops the server.

Choose **Review connection…** and verify that you trust the process listening at the displayed address. Check the exact model and context size. **Connect for this chat** requests the model list once and switches this chat to the reviewed model. Future prompts can include chat history and attachments. Other chats and the default model stay unchanged.

Select **Refresh server settings → Review disconnect… → Disconnect chat** to close the connection. The saved model stays selected but unavailable until you connect again or choose another model. Closing the server connection, switching chats, changing settings or restarting the app can require fresh approval. There is no automatic reconnect or fallback. Each review expires after 30 seconds.

## Run a saved recipe

In **Settings → Recipes**, choose **New recipe…**, give it a name and select an installed GGUF model. Review the file before saving. Saving, editing and removing a recipe leave the model files on disk. Private launch options stay hidden and survive edits.

**Launch…** uses the profile’s managed llama.cpp engine and its current settings. The engine ignores extra arguments and environment variables saved on the recipe. Stop a running recipe before launching another. If a model was loaded directly, eject it from **Local models** first. **Cancel launch…** targets the pending job. **Restart…** and **Stop…** target the running process you reviewed. Another chat using that process can be interrupted.

After repeated failures the host can pause launches for that recipe. Wait a few minutes, then choose **Refresh**. When the pause ends, choose **Launch…** or **Restart…** to try again. You can still stop a running recipe or edit or remove an inactive one.

Refresh after a lost connection or an unexpected change. The app checks status without repeating the action. Remote recipes, recipes with automatic startup enabled and recipes on older hosts are read-only.

If the previous app queued a remote recipe or a runtime this desktop cannot run, that job can block other launches. In the regular main window, choose **Review cancellation…** when available. Check the recipe, runtime and job ID, then choose **Cancel queued launch** or **Back**. Cancellation affects only this pending job. The previous app can queue another launch if automatic startup is enabled. Choose **Refresh** to check the latest status after a cancellation attempt.
