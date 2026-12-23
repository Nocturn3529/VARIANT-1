from __future__ import annotations

import os

import httpx

from model_runtime.context import LocalModelMismatch
from model_runtime.verified_http import VerifiedLoopback


class BorrowedUnavailable(LocalModelMismatch):
    def __init__(self):
        super().__init__("Cannot verify the running llama.cpp server. Check its model path and connection.")


def _model_key(value):
    if not isinstance(value, str) or not os.path.isabs(value):
        raise BorrowedUnavailable()
    if os.name == "nt":
        value = value.removeprefix("\\\\?\\")
    return os.path.normcase(value)


class BorrowedLlama(VerifiedLoopback):
    def __init__(self, engine):
        super().__init__(engine.base_url, BorrowedUnavailable)
        self.model = engine.model

    async def verify(self, connection, request):
        props = await self.read_json(connection, "/props", 4 * 1024 * 1024)
        if _model_key(props["model_path"]) != _model_key(self.model):
            raise BorrowedUnavailable()


def borrowed(engine):
    return getattr(engine, "runtime_id", None) == "llamacpp" and not getattr(engine, "autostart", True)


def binding(engine):
    if borrowed(engine):
        return BorrowedLlama(engine)
    return None


def local_client(engine, **options):
    return httpx.AsyncClient(transport=binding(engine), trust_env=False, **options)
