"""Keep the Rust and Python installers on the same published release."""

import json
from pathlib import Path

from model_runtime.llama_runtime_pins import LLAMA_ASSET_PINS, LLAMA_TAG


def test_native_llama_release_matches_pinned_distributions():
    path = Path(__file__).resolve().parents[2] / "rust/host/src/installer/release.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    assert manifest["tag"] == LLAMA_TAG
    assert manifest["assets"] == {name: list(pin) for name, pin in LLAMA_ASSET_PINS.items()}
