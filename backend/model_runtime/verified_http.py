from __future__ import annotations

import asyncio
import json

import httpcore
import httpx

from model_runtime.recovery_authority import recheck_transport


def _unique_fields(fields):
    values = dict(fields)
    if len(values) != len(fields):
        raise ValueError("Duplicate JSON field")
    return values


class _Reply(httpx.AsyncByteStream):
    def __init__(self, response, unavailable, retain):
        self.retain = retain
        self.body = response.aiter_stream()
        self.unavailable = unavailable
        self.response = response

    async def __aiter__(self):
        try:
            async for chunk in self.body:
                yield chunk
        except Exception as exc:
            raise self.unavailable() from exc

    async def aclose(self):
        try:
            if self.retain:
                async with asyncio.timeout(1):
                    remaining = 65536
                    async for chunk in self.body:
                        remaining -= len(chunk)
                        if remaining < 0:
                            break
        except Exception:
            pass
        finally:
            await self.response.aclose()


class VerifiedLoopback(httpx.AsyncBaseTransport):
    retain = False

    def __init__(self, base, unavailable):
        self.base = base
        self.unavailable = unavailable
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
            raise self.unavailable()
        return self._connection

    async def read_json(self, connection, path, limit, headers=None):
        recheck_transport()
        body = bytearray()
        async with connection.stream("GET", self.base + path, headers=headers) as response:
            if response.status != 200:
                raise self.unavailable()
            async for chunk in response.aiter_stream():
                if len(body) + len(chunk) > limit:
                    raise self.unavailable()
                body.extend(chunk)
        if not connection.is_available():
            raise self.unavailable()
        result = json.loads(body, object_pairs_hook=_unique_fields)
        if not isinstance(result, dict):
            raise self.unavailable()
        return result

    async def verify(self, connection, request):
        raise NotImplementedError

    async def handle_async_request(self, request):
        try:
            url = httpcore.URL(str(request.url))
            if (not self.serves(request.url) or url.scheme != b"http"
                    or request.url.userinfo or request.method != "POST"):
                raise self.unavailable()
            async with asyncio.timeout(5):
                recheck_transport()
                connection = await self._socket(url)
                recheck_transport()
                await self.verify(connection, request)
            recheck_transport()
            response = await connection.handle_async_request(httpcore.Request(
                method="POST", url=url, headers=request.headers.raw,
                content=request.stream, extensions=request.extensions,
            ))
            return httpx.Response(
                status_code=response.status, headers=response.headers,
                stream=_Reply(response, self.unavailable, self.retain), extensions=response.extensions,
            )
        except self.unavailable:
            raise
        except Exception as exc:
            raise self.unavailable() from exc
