VARIANT-1 user-supplied speech models

For speech recognition, place a complete whisper.cpp server distribution in whisper/.
On Windows, include whisper-server.exe and its adjacent DLLs.
On macOS and Linux, include an executable whisper-server and its required libraries.
Place a compatible ggml *.bin model in the same folder.
VARIANT-1 uses the configured model filename when present, otherwise the first *.bin.

For text to speech, install and start your own Kokoro-compatible speech server.
Set its API base URL in Settings > Voice > Kokoro (including /v1), model and voice, then Preview.
The packaged application does not install the engine or weights.
Dropping ONNX/voice files is only supported by the optional source-development engine.

Use Settings > Voice to refresh availability.
