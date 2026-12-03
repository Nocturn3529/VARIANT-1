"""Bounded reads from a Starlette TestClient WebSocket."""

from collections import deque
import json

import anyio


def receive_until(ws, expected, limit=40, *, forbidden=(), timeout_s=15):
    recent = deque(maxlen=8)

    def failure(reason):
        return AssertionError(
            f"Waiting for {expected!r}: {reason}; recent frame types: {list(recent)}"
        )

    async def read():
        try:
            with anyio.fail_after(timeout_s):
                for _ in range(limit):
                    # Starlette's synchronous receive_json waits on this same
                    # ASGI stream through the portal, without a cancellation scope.
                    frame = await ws._send_rx.receive()
                    if frame["type"] != "websocket.send":
                        raise failure(f"{frame['type']} (code {frame.get('code')})")
                    try:
                        event = json.loads(frame.get("text") or frame.get("bytes", b""))
                    except ValueError as exc:
                        raise failure("invalid JSON frame") from exc
                    kind = event.get("type") if isinstance(event, dict) else None
                    if not isinstance(kind, str):
                        raise failure("missing frame type")
                    recent.append(kind)
                    if kind in forbidden:
                        raise failure(f"unexpected {kind!r}")
                    if kind == expected:
                        return event
        except TimeoutError as exc:
            raise failure(f"timeout after {timeout_s:g}s") from exc
        except (anyio.EndOfStream, anyio.ClosedResourceError) as exc:
            raise failure("WebSocket closed") from exc
        raise failure(f"frame limit {limit} reached")

    return ws.portal.call(read)
