from __future__ import annotations

import asyncio
import json
import os

import httpcore
import httpx

from model_runtime.context import LocalModelMismatch


class BorrowedUnavailable(LocalModelMismatch):
    def __init__(self):
        super().__init__("Cannot verify the running llama.cpp server. Check its model path and connection.")


def _model_key(value):
    if not isinstance(value, str) or not os.path.isabs(value):
        raise BorrowedUnavailable()
    if os.name == "nt":
        value = value.removeprefix("\\\\?\\")
    return os.path.normcase(value)


def _unique_fields(fields):
    values = dict(fields)
    if len(values) != len(fields):
        raise BorrowedUnavailable()
    return values


class _Reply(httpx.AsyncByteStream):
    def __init__(self, response):
        self.response = response

    async def __aiter__(self):
        try:
            async for chunk in self.response.aiter_stream():
                yield chunk
        except Exception as exc:
            raise BorrowedUnavailable() from exc

    async def aclose(self):
        await self.response.aclose()


class BorrowedLlama(httpx.AsyncBaseTransport):
    def __init__(self, engine):
        self.base = engine.base_url
        self.model = engine.model
        self._connection = None
        self._opened = False

    def serves(self, endpoint):
        return httpcore.URL(str(httpx.URL(endpoint))).origin == httpcore.URL(self.base).origin

    async def aclose(self):
        if self._connection is not None:
            await self._connection.aclose()

    async def _socket(self, url):
        if not self._opened:
            self._opened = True
            stream = await httpcore.AnyIOBackend().connect_tcp(url.host.decode("ascii"), url.origin.port)
            self._connection = httpcore.AsyncHTTP11Connection(origin=url.origin, stream=stream)
        elif self._connection is None or not self._connection.is_available():
            raise BorrowedUnavailable()
        return self._connection

    async def _verify(self, connection):
        body = bytearray()
        async with connection.stream("GET", self.base + "/props") as props:
            if props.status != 200:
                raise BorrowedUnavailable()
            async for chunk in props.aiter_stream():
                if len(body) + len(chunk) > 4 * 1024 * 1024:
                    raise BorrowedUnavailable()
                body.extend(chunk)
        props = json.loads(body, object_pairs_hook=_unique_fields)
        if _model_key(props["model_path"]) != _model_key(self.model):
            raise BorrowedUnavailable()
        if not connection.is_available():
            raise BorrowedUnavailable()

    async def handle_async_request(self, request):
        try:
            url = httpcore.URL(str(request.url))
            if (not self.serves(request.url) or url.scheme != b"http"
                    or request.url.userinfo or request.method != "POST"):
                raise BorrowedUnavailable()
            async with asyncio.timeout(5):
                connection = await self._socket(url)
                await self._verify(connection)
            response = await connection.handle_async_request(httpcore.Request(
                method="POST", url=url, headers=request.headers.raw,
                content=request.stream, extensions=request.extensions,
            ))
            return httpx.Response(
                status_code=response.status, headers=response.headers,
                stream=_Reply(response), extensions=response.extensions,
            )
        except BorrowedUnavailable:
            raise
        except Exception as exc:
            raise BorrowedUnavailable() from exc


def borrowed(engine):
    return getattr(engine, "runtime_id", None) == "llamacpp" and not getattr(engine, "autostart", True)


def binding(engine):
    if borrowed(engine):
        return BorrowedLlama(engine)
    return None


def local_client(engine, **options):
    return httpx.AsyncClient(transport=binding(engine), trust_env=False, **options)
