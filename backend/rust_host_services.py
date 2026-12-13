from __future__ import annotations

import ctypes
from functools import cache
import os
from pathlib import Path


SELECTOR = "VARIANT1_RUST_HOST_SERVICES"


@cache
def selected_library() -> ctypes.CDLL | None:
    setting = os.environ.get(SELECTOR)
    if setting is None:
        return None
    if not Path(setting).is_absolute():
        raise RuntimeError(f"{SELECTOR} requires an absolute library path")
    try:
        path = Path(setting).resolve(strict=True)
        if not path.is_file():
            raise OSError("expected a library file")
        library = ctypes.CDLL(str(path))
        version = library.variant1_host_services_abi
        version.argtypes = []
        version.restype = ctypes.c_uint32
        if version() != 1:
            raise RuntimeError(f"{SELECTOR} requires host services ABI 1")
        for name in (
            "variant1_read_file", "variant1_bridge_verify", "variant1_bridge_response",
            "variant1_bridge_next", "variant1_bridge_free",
        ):
            getattr(library, name)
    except (AttributeError, OSError, ValueError) as exc:
        raise RuntimeError(f"Cannot load {SELECTOR}: {exc}") from exc
    return library
