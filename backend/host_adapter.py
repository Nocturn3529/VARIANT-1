from __future__ import annotations

import json
import os
import secrets
import socket
import sys


def main() -> int:
    announcement = os.dup(sys.stdout.fileno())
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    config = json.loads(sys.stdin.buffer.readline(16_384))
    parent = int(config["host_pid"])
    if parent <= 1 or os.getppid() != parent:
        raise RuntimeError("Native host is unavailable")

    import lifecycle
    lifecycle.protect_desktop_log_pipes()
    import httpx
    import server
    import uvicorn
    import ws_dispatch
    import ws_work

    address = f"http://127.0.0.1:{int(config['port'])}"
    secret = config["private_key"].encode("ascii")
    server.AUTH_TOKEN = config["token"]
    if server.INSTANCE_ID != config["instance_id"]:
        raise RuntimeError("Native host identity mismatch")
    runtime = server._RUNTIME
    runtime.update(ui_pid=parent, port=int(config["port"]), port_file=None)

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
        await server.app(scope, receive, send)

    if config.get("socket"):
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(config["socket"])
        port = 0
    else:
        listener = server._bind_server_socket(0)
        port = listener.getsockname()[1]
    with listener, os.fdopen(announcement, "wb") as channel:
        listener.set_inheritable(False)
        options = uvicorn.Config(
            private_app, host="127.0.0.1", port=port, proxy_headers=False,
            log_level="warning", access_log=False, timeout_graceful_shutdown=3,
            ws_per_message_deflate=False,
        )
        service = uvicorn.Server(options)
        runtime["server"] = service
        publication = server.publish_bridge(server.APP, address)
        try:
            channel.write(json.dumps({
                "pid": os.getpid(), "port": port, "version": server.VERSION,
                "instance_id": server.INSTANCE_ID,
            }).encode() + b"\n")
            channel.flush()
            service.run(sockets=[listener])
            return 0 if service.started else 1
        finally:
            runtime.pop("server", None)
            publication.close()


if __name__ == "__main__":
    sys.exit(main())
