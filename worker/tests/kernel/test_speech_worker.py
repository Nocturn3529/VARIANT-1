from io import BytesIO
import sys
from types import SimpleNamespace

import pytest

from kernel_runtime import speech_worker


def test_edge_sdk_receives_only_the_selected_voice_text_and_rate(monkeypatch):
    calls = []

    class Client:
        def __init__(self, text, **settings):
            calls.append((text, settings))

        async def stream(self):
            yield {"type": "WordBoundary", "data": b"ignored"}
            yield {"type": "audio", "data": b"first"}
            yield {"type": "audio", "data": b"second"}

    monkeypatch.setitem(sys.modules, "edge_tts", SimpleNamespace(Communicate=Client))
    output = BytesIO()
    job = {"text": "नमस्ते", "voice": "fixture", "speed": 1.25, "model": "", "other": "ignored"}
    speech_worker.synthesize("edge", job, output)
    assert calls == [("नमस्ते", {"voice": "fixture", "rate": "+25%"})]
    assert output.getvalue() == b"firstsecond"


def test_unknown_engine_does_not_load_a_module_or_write_audio():
    output = BytesIO()
    with pytest.raises(ValueError, match="unknown speech engine"):
        speech_worker.synthesize("unknown", {"text": "", "voice": "", "speed": 1, "model": ""}, output)
    assert output.getvalue() == b""
