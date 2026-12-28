# Footer, usage and saved context

[Desktop guide](../NATIVE_DESKTOP.md) · [Chat lifecycle, turns and saved context](../host/sessions.md)

## Use the footer

Footer tools leave the right panel and its open files in place. In a narrow window, hover over a footer icon to see its name.

- **Overview** opens over the workspace. Choose **Inference**, **System**, **Cloud** or **Models**. Use the pop-out button to open a separate window. In either Overview or Log monitor, **Pin** keeps that window on top and **Dock** returns it to the main window. Close any open review there before docking.
- **System** shows the last 60 seconds of samples while Overview is open. Hover over a chart to inspect a sample. The VARIANT-1 share is included in the total. On a Mac without disk activity percentages, the disk chart shows read and write throughput. A dash means the device or host did not provide a measurement.
- **Log monitor** opens a separate window for the same session events as **Live Logs** in a regular native profile. Watch chat changes, model selections, streaming replies and tool results as they happen. Filter by text or severity and use **Wrap** for long lines. Scroll up to pause following the stream. Choose **Latest** or the new-line count to resume. **Copy** copies the times and labels for all retained events. **Clear** empties the shared list and leaves it ready for the next event.
- **Cache** opens the current chat’s runtime details. Warm means the last measured request reused prompt tokens. Cold means it reported zero. A dash means there is no current measurement. Choose **Manage kernels** in the main window to see live Python sessions and the current chat’s Python controls.
- **Mutation** changes tool authoring for the current chat when the host allows it. The version at the far right opens **Updates** for manual release checks.

## Check usage

Open **Settings → Application → Usage** in the main window to read this profile’s totals for today in UTC. Select **7 days** or **30 days** for a longer range through today. **Refresh** reads the report again. Only reported tokens count toward totals. A partial cost includes known prices only. Warnings about unconfirmed totals or ledger failures apply across the profile since launch.

The recent list shows this chat’s requests among the last 32 held in memory across all chats since launch. It is independent of the date range and clears on restart. Opening Usage does not contact a provider.

Choose **Performance…** for a snapshot of system CPU and memory and the last five minutes of local llama.cpp activity. The report includes up to 512 finished requests across chats since launch. Output tokens and timings cover successful requests only. **Refresh** takes another reading. **Back to usage** returns to the profile totals.

## Inspect saved context for this chat

In the main window, open **Settings → Tools → External context** to list this chat’s saved views. Choose **Capture view…** and review what will be saved before choosing **Save view**. The view keeps retained chat messages, Python cells and snapshot metadata in this profile. A trial saves to the trial copy. **Capture latest…** saves a separate view and keeps the earlier one intact.

Open a view to see its counts. Choose **Read entries** to browse in capture order, or filter by kind and choose **Search view**. Search covers retained text and snapshot metadata. For a cell, inspect source, result, text or output separately. Choose **Next entries** or **Previous page** to browse results. Use **Next text** and **Previous text** inside a long entry. **Clear search** returns to the unfiltered text for the selected kind. These controls send no prompt and run no commands. If a save is unconfirmed, reload the list to check whether it succeeded.

### Export a saved view

When the native host supports export, open a saved view in the main window and choose **Export view…**. Select Markdown or JSON Lines and enter the full path to a new file, including its extension. Use an existing folder outside the active profile. On Windows, use a local drive. Choose **Review export** to check the chat, saved view, format and exact destination. **Back** lets you change the choice. Only **Create file** requests a write. Existing files stay unchanged.

The file covers the entire saved view, including entries outside the current filter. Retained messages, Python cells and snapshot details can contain private information. Referenced binary files are omitted. A trial also writes outside its copy, so removing the trial leaves the exported file in place.

The host reports the saved path, byte count, SHA-256 and any unavailable text parts. On macOS, paths under `/tmp`, `/var` and `/etc` may appear under `/private` in the report. If confirmation is lost, inspect the chosen destination before starting a fresh export. The app never retries an export automatically.
