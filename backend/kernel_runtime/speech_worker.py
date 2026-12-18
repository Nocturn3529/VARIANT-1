from __future__ import annotations

import importlib.util
import io
import json
import os
import struct
import sys
import wave
from typing import BinaryIO


def main() -> int:
    with os.fdopen(os.dup(1), "wb") as out:
        os.dup2(2, 1)
        job = json.load(sys.stdin.buffer)
        engine = job["provider"]
        packaged = getattr(sys, "frozen", False)
        if engine == "probe":
            if packaged:
                from edge_tts import Communicate

                available = ["edge"] if callable(Communicate) else []
            else:
                available = [
                    key for key, module in job["modules"].items()
                    if importlib.util.find_spec(module)
                ]
            out.write(json.dumps(available).encode())
        elif packaged and engine != "edge":
            raise ValueError("Speech engine unavailable in packaged worker")
        else:
            synthesize(engine, job, out)
    return 0


def synthesize(engine: str, job: dict, out: BinaryIO) -> None:
    text, voice, speed, model = (job[k] for k in ("text", "voice", "speed", "model"))
    rate = 24000
    if engine == "edge":
        import asyncio
        import edge_tts

        async def run():
            source = edge_tts.Communicate(text, voice=voice, rate=f"{round((speed - 1) * 100):+d}%")
            async for part in source.stream():
                if part.get("type") == "audio":
                    out.write(part["data"])

        asyncio.run(run())
        return
    if engine == "piper":
        from piper import PiperVoice

        source = PiperVoice.load(model)
        data = io.BytesIO()
        with wave.open(data, "wb") as stream:
            try:
                from piper import SynthesisConfig
            except ImportError:
                source.synthesize_wav(text, stream)
            else:
                source.synthesize_wav(text, stream, syn_config=SynthesisConfig(length_scale=1.0 / speed))
        out.write(data.getvalue())
        return
    if engine == "kokoro":
        from kokoro_onnx import Kokoro

        source = Kokoro(model, job["voices"])
        names = sorted(map(str, source.get_voices() or []))
        if job["list"]:
            out.write(json.dumps(names).encode())
            return
        if names and voice not in names:
            voice = "af_nova" if "af_nova" in names else names[0]
        samples, rate = source.create(text, voice=voice, speed=speed, lang="en-us")
    elif engine == "kittentts":
        from kittentts import KittenTTS

        samples = KittenTTS(model).generate(text, voice=voice, speed=speed, clean_text=job["clean"])
    elif engine == "neutts":
        from pathlib import Path

        from neutts import NeuTTS

        device = job["device"]
        source = NeuTTS(
            backbone_repo=model, backbone_device="gpu" if device == "cuda" else device,
            codec_repo="neuphonic/neucodec", codec_device=device,
        )
        ref = Path(job["ref_text"]).read_text(encoding="utf-8").strip()
        samples = source.infer(text, source.encode_reference(job["ref_audio"]), ref)
    else:
        raise ValueError("unknown speech engine")
    import numpy as np

    samples = np.asarray(samples, dtype=np.float32).reshape(-1)
    out.write(struct.pack("<I", int(rate or 24000)))
    out.write((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())


if __name__ == "__main__":
    raise SystemExit(main())
