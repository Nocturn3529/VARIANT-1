from __future__ import annotations

import json
import os
import secrets
import socket
import sys
from pathlib import Path


def _venv_parent(host: int, launcher: int, server: int) -> bool:
    import psutil

    if min(host, launcher, server) <= 1 or len({host, launcher, server}) != 3:
        return False
    try:
        owner, redirector, service = (psutil.Process(pid) for pid in (host, launcher, server))
        expected = Path(__file__).resolve().parent / ".venv" / "Scripts" / "python.exe"
        return (
            service.ppid() == launcher
            and redirector.ppid() == host
            and owner.create_time() <= redirector.create_time() <= service.create_time()
            and os.path.samefile(redirector.exe(), expected)
            and all(process.is_running() for process in (owner, redirector, service))
        )
    except (OSError, ValueError, OverflowError, psutil.Error):
        return False


def _matches_host(config: dict) -> bool:
    host = config["host_pid"]
    server = os.getpid()
    parent = os.getppid()
    launcher = config.get("launcher_pid", server)
    if type(host) is not int or type(launcher) is not int or host <= 1 or host == server:
        return False
    if parent == host:
        return launcher == server
    return (
        sys.platform == "win32"
        and parent == launcher
        and _venv_parent(host, launcher, server)
    )


def bootstrap() -> tuple[int, dict]:
    announcement = os.dup(sys.stdout.fileno())
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    try:
        config = json.loads(sys.stdin.buffer.readline(16_384))
        if not _matches_host(config):
            raise ValueError
        if not config["instance_id"] or config["instance_id"] != os.environ.get("VARIANT1_BACKEND_INSTANCE_ID"):
            raise ValueError
        if not 0 < int(config["port"]) <= 65535:
            raise ValueError
        for key in ("private_key", "token"):
            if not isinstance(config[key], str) or len(config[key]) != 48 or len(bytes.fromhex(config[key])) != 24:
                raise ValueError
        return announcement, config
    except (KeyError, TypeError, ValueError, OverflowError):
        os.close(announcement)
        raise RuntimeError("Invalid native host bootstrap") from None


def websocket_protocol():
    from uvicorn.protocols.websockets.auto import AutoWebSocketsProtocol
    from uvicorn.protocols.websockets.websockets_sansio_impl import WebSocketsSansIOProtocol
    from websockets.protocol import State

    if AutoWebSocketsProtocol is not WebSocketsSansIOProtocol:
        return AutoWebSocketsProtocol

    class AdapterWebSocket(WebSocketsSansIOProtocol):
        def shutdown(self):
            # A close frame may already be queued while Uvicorn still tracks the connection.
            if self.handshake_complete and self.conn.state is State.CLOSING:
                self.stop_keepalive()
                self.transport.close()
                return
            super().shutdown()

    return AdapterWebSocket


def serve(startup, *, app, host, runtime, bind_socket, publish_bridge) -> int:
    import httpx
    import uvicorn
    import ws_dispatch
    import ws_work

    announcement, config = startup
    address = f"http://127.0.0.1:{int(config['port'])}"
    secret = config["private_key"].encode("ascii")
    runtime.update(ui_pid=int(config["host_pid"]), port=int(config["port"]), port_file=None)

    async def inspect_state(srv, websocket, session, msg):
        pinned = str(session.viewed_session_id or "") if session.view_role == "detached_chat" else None
        payload = {"message": msg, "pinned_chat_id": pinned}
        if msg["type"].startswith("work:"):
            payload["work_chat_id"] = ws_work._chat_id(srv, session)
            if msg["type"] == "work:get":
                state = dict(srv.require_runtime().work.state())
                state.pop("database", None)
                payload["work_state"] = state
        async with httpx.AsyncClient(trust_env=False, timeout=35) as client:
            response = await client.post(
                f"{address}/_runtime/session",
                headers={"x-variant1-runtime": config["private_key"]},
                json=payload,
            )
        response.raise_for_status()
        await websocket.send_json(response.json())

    for name in ("chat:search", "chat:history:around", "work:get", "work:jobs", "work:events"):
        ws_dispatch.HANDLERS[name] = inspect_state

    async def private_app(scope, receive, send):
        if scope["type"] != "lifespan":
            presented = [v for k, v in scope["headers"] if k == b"x-variant1-runtime"]
            if len(presented) != 1 or not secrets.compare_digest(presented[0], secret):
                if scope["type"] == "websocket":
                    await send({"type": "websocket.close", "code": 1008})
                else:
                    await send({"type": "http.response.start", "status": 403, "headers": []})
                    await send({"type": "http.response.body", "body": b""})
                return
            scope["headers"] = [(k, v) for k, v in scope["headers"] if k != b"x-variant1-runtime"]
            scope["client"] = ("127.0.0.1", 0)
        await app(scope, receive, send)

    if config.get("socket"):
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(config["socket"])
        port = 0
    else:
        listener = bind_socket(0)
        port = listener.getsockname()[1]
    with listener, os.fdopen(announcement, "wb") as channel:
        listener.set_inheritable(False)
        options = uvicorn.Config(
            private_app, host="127.0.0.1", port=port, proxy_headers=False,
            log_level="warning", access_log=False, timeout_graceful_shutdown=3,
            ws=websocket_protocol(), ws_per_message_deflate=False,
        )
        service = uvicorn.Server(options)
        runtime["server"] = service
        publication = publish_bridge(host, address)
        try:
            channel.write(json.dumps({
                "pid": os.getpid(), "port": port, "version": host.version,
                "instance_id": host.instance_id,
            }).encode() + b"\n")
            channel.flush()
            service.run(sockets=[listener])
            return 0 if service.started else 1
        finally:
            runtime.pop("server", None)
            publication.close()
