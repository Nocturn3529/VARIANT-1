# Dictation and spoken replies

[Desktop guide](../NATIVE_DESKTOP.md) · [Tools, permissions and plugins](../host/tools.md)

## Voice settings

With native Rust services, open **Settings → Tools → Voice** to choose available providers for spoken replies and transcription. You can pick a voice when the provider lists voices. Adjust speed from 0.25× to 4× and choose **Review speed…** to see the proposed change. Check the destination and choose **Save voice setting**. Each change applies to all chats in this profile. An expired review requires a refresh. A lost confirmation never resubmits the change.

In the regular main window, choose **Provider options** and then **Edit…** beside a provider. Spoken replies and transcription have separate settings. Depending on the provider, you can type a custom voice name or ID, choose a suggestion, set a model, or supply a language code such as `fr-CA`. Choose **Review provider settings…**, check the changed fields, then choose **Save voice setting**. You can prepare a provider without selecting it.

For an editable API base URL, use the service default or a numeric loopback address with no path, `/v1` or `/api/v1`. Turn off **Read replies aloud** before changing the active voice destination. A key approved for one destination stays bound to it. Check the new address before adding a key in **Speech keys**.

On macOS, **Local voice models** reveals existing, verified **Whisper** and **Kokoro** folders in Finder. For a managed Whisper server, enter the `.bin` filename from the Whisper folder or leave the field blank for discovery. A missing explicit selection makes local transcription unavailable. If you run the server yourself, leave the filename blank. For Piper, use an absolute `.onnx` path. For NeuTTS, select a device and use absolute paths for the reference audio and its matching `.txt` transcript. Use only recordings you have permission to use. Saving settings does not install models or engines. See [packaged speech support](../host/tools.md#reviewing-speech-and-dictation).

Open **Speech keys** to add, replace or clear a dedicated key for transcription or spoken replies. If access is off, enable **Accounts → Credential access → Connected services** and restart. Check the service and exact address before confirming. Saving makes no test call and keeps the selected provider. Clearing a key may restore use of a shared model account. If **Read replies aloud** is on, subsequent replies can use the new key automatically.

**Read replies aloud** starts off. Enabling it sends completed replies to the selected speech provider, which may process them remotely and charge for use. Turning it off remains available even when that provider is unavailable. Selecting a transcription provider does not capture or send audio.

In a regular macOS profile, choose **Review sample…** in the main window when the selected voice supports it. Check the destination, voice, speed and key use. **Play sample** requests “Hello from VARIANT-1.” once. A keyed service receives its dedicated speech key and may charge for the request. The sample uses no chat text, reference audio or shared model key. **Back** declines. **Cancel sample** prevents playback but cannot recall a submitted request. **Stop playback** stops the sound on this Mac. Use **Refresh** for another review.

### Dictate a draft on macOS

In the packaged native app, choose **Dictate a message** beside Send. Check which transcription provider will receive the audio, then choose **Record**. If macOS asks for access, grant it and choose **Record** again. Choose **Stop recording** when you finish. Recording stops after two minutes. Leaving the window during recording discards the clip.

While recording, the waveform shows recent levels from the same audio locally. With reduced motion enabled, the timer remains visible and the waveform stays hidden.

**Transcribe** sends this recording to the displayed provider. A cloud provider may retain the audio or charge for processing. You can cancel before this step to discard the recording. Once processing starts, cancelling may leave the provider working on audio it has already received.

Review the transcript and choose **Add to draft** to append it to the current chat. You can edit it before choosing **Send**. Switching chats or disconnecting discards the pending dictation.

### Listen to replies on macOS

In the main window of a regular native profile, choose **Play reply…** under a saved assistant message. For a new reply, Play appears once the host identifies the exact saved message. If that confirmation is missing, reopen the chat to load the saved copy. You can choose a message from an earlier history page too. The control requires a complete saved reply of up to 12,000 characters and an idle chat.

Check the text, voice, speed and destination. The review shows the original text, including Markdown, with outer whitespace removed. **Approve and play** requests audio once. It leaves **Read replies aloud** unchanged. A speech service can receive and retain the text and charge for processing. Even a service running on this computer can forward requests. A keyed service must use a dedicated speech credential.

Choose **Cancel** before approval to send no text to the speech service. **Stop** prevents further playback on this Mac. It cannot recall text already sent. If audio is too large to play, try a shorter reply. If playback is unconfirmed or the chat changes, open a new review before trying again.

With **Read replies aloud** enabled, automatic playback starts only after a message you submitted in this window finishes successfully in the current chat. Use **Skip speech** while waiting or **Stop speech** during playback. Starting a new turn, switching or deleting the chat, disabling speech or losing the connection discards the pending audio and stops playback. Returning to the chat won’t replay it.
