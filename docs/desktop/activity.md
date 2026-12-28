# Footer, usage and saved context

[Desktop guide](../NATIVE_DESKTOP.md) · [Chat lifecycle, turns and saved context](../host/sessions.md)

## Try a Python task with five refunds

In an empty first chat, choose **Draft CSV example**. You can also find it in **Settings → Get started** in an empty chat. VARIANT-1 puts five sample rows and a question in the composer. Your own drafts and attachments stay in place. Nothing runs until you send the draft.

Check the model picker and the billing note above the composer. ChatGPT can use plan allowances or credits. API keys can incur separate charges. Go balance settings and the type of MiniMax key affect billing. The note describes the route. It cannot confirm remaining credit or the final cost. If the model is unavailable, choose **Continue setup**.

1. Send the sample to ask which orders had two refunds. A17 should have two refunds totaling 48 and B42 should have two totaling 22.
2. Open **What changed?** beneath the answer. Find the Python cell, choose **Inspect output** when offered, then **Pin result**.
3. If you sent the original sample unchanged, choose **Draft follow-up**. Review and send “Exclude December and compare both results.” Keeping the same chat lets Python reuse the table if it is still available.
4. Pin the second result. Only A17 should still qualify. The two readings appear below the conversation, side by side in a wide pane and stacked in a narrow one. Use **View pin A** or **View pin B** to jump to them. **Go to answer** returns to the matching response when it’s on the current page.

## Check a run before continuing

Choose **What changed?** under an answer in a regular native profile, including after reopening a chat or viewing an earlier page. This asks the local host for that run’s recorded outcomes. **Refresh** reads them again. Neither action repeats a command, contacts a model or writes a file. Older runs may have no recorded outcomes. One disclosure covers the last visible answer in a run with several replies.

- **Outcome unknown** and **Pending** appear first. Check the actual destination before repeating a send, purchase or other action.
- **Matched at read** means the recorded bytes matched when checked. For a deletion, **Absent at read** means the path was still absent. A file can change again after the check. **Earlier version** can refer to an earlier output or a previous project revision.
- A command’s exit code is the observed process result. **File version unverified** means the record cannot establish which files the command read or which versions it checked. **Earlier project** flags a previous project binding. An exit code of zero does not establish a test count or guarantee that the current code passes.
- **Review current path** filters current Git changes to the exact recorded path for an eligible patch or output in the same project revision. Choose a staged or unstaged row to inspect its diff. No match means Review has no matching change in that scope. **Clear filter** restores the full list. **Differs from verified export** means the saved export was verified and the project file differed when checked.
- **Review project changes** opens Review for the whole current project, including other edits. **Inspect execution** shows the recorded calls. When available, **Recent Python cells** opens the chat’s recent history. Match the generation and cell number. **Inspect output** shows a saved preview of up to 800 characters. **Inspect source** identifies the cell or output reference when available.

Pins are temporary snapshots for the current window and chat. A refresh can flag a **Stale pin** if the record changed or can no longer be confirmed. Remove it and pin the new reading to update the comparison. Switching chats, changing project or branch, reconnecting, docking or detaching can clear pins. You can read the underlying records again from saved answers.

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
