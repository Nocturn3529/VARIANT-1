"""Socket-local review of a single action on an existing search service."""

from __future__ import annotations

import re
import secrets
import time
from dataclasses import dataclass

from .providers import provider_name
from .selection import matches_local_endpoint, reviewed_access


_STATUS = "searxng:status"
_ACTIONS = {_STATUS: "check", "searxng:start": "start", "searxng:stop": "stop"}
_INVALID = "SearXNG did not confirm the request. Check the saved settings and refresh status."
_LIFETIME = 120


@dataclass(frozen=True)
class Review:
    id: str
    request: str
    action: str
    base: str
    expires: float
    target: tuple
    viewed: str


def _require(ok):
    if not ok:
        raise ValueError(_INVALID)


def _target(manager):
    record = manager.recorded()
    runtime = manager.runtime_path()
    if record:
        runtime = manager.runtime_path(record[0])
        _require(runtime)
    return (manager.base_url, manager.docker_image, manager.container_name, manager.managed,
            manager.autostart, runtime, record)


def _status(srv):
    manager = srv.searxng
    view = manager.public_status()
    if view.get("error"):
        view["error"] = _INVALID
    view["allowed_actions"] = actions = []
    view["runtime"] = str(view["runtime"]).lower().removesuffix(".exe")
    cfg = srv.tools_cfg.web_search
    if manager._start_lock.locked() or not matches_local_endpoint(cfg, manager.base_url):
        return view
    if not srv.tools_cfg.web_search_is_current():
        return view
    block = cfg["searxng"]
    if (block.get("managed") is not manager.managed
            or block.get("autostart") is not manager.autostart):
        return view
    if provider_name(cfg) == "searxng":
        reviewed_access(cfg, "searxng")
        if "native_choice" in cfg:
            row = cfg["native_choice"]
            _require(row.get("managed") is manager.managed and row.get("autostart") is manager.autostart)
        actions.append("check")
        if (manager.managed and not manager.ready and not view["running"]
                and view["runtime"] in ("docker", "podman")
                and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", manager.container_name)
                and re.fullmatch(r"[a-z0-9][A-Za-z0-9._:/@-]{0,383}", manager.docker_image)):
            actions.append("start")
    if view["managed"] and view["running"] and view["owned"]:
        actions.append("stop")
    return view


def _binding(srv, action, view):
    manager = srv.searxng
    _require(action in view["allowed_actions"])
    target = _target(manager)
    record = target[-1]
    if action == "stop":
        _require(record and record[1] == manager.owner_id)
    if record:
        _require(record[0] == view["runtime"])
    return (manager, manager.control_revision, target)


async def _apply(srv, pending):
    manager, revision, target = pending.target

    def verify():
        _require(srv.searxng is manager and revision == manager.control_revision
                 and srv.tools_cfg.web_search_is_current() and _target(manager) == target)

    _require(not manager._start_lock.locked())
    async with manager._start_lock:
        verify()
        try:
            if pending.action == "start":
                await manager._start_unlocked(ready_timeout_s=90, force=True, verify=verify)
            elif pending.action == "stop":
                _require(await manager._stop_owned(verify=verify))
                manager.ready = False
                manager.last_error = ""
            else:
                await manager.probe()
        finally:
            manager.control_revision += 1


def _operation(msg):
    if "review_id" in msg or "approved" in msg:
        return "decision"
    if "review" in msg:
        return "review"
    if "passive" in msg:
        return "snapshot"
    return "legacy"


async def _handle(srv, socket, session, msg, operation, request):
    pending = getattr(socket, "_searxng_review", None)
    socket._searxng_review = None
    _require(getattr(session, "view_role", "main") == "main")
    viewed = str(getattr(session, "viewed_session_id", ""))
    manager = srv.searxng
    kind = msg["type"]
    _require(kind in _ACTIONS and manager is not None)
    if operation == "legacy":
        if kind == "searxng:stop":
            _require(request and msg.keys() == {"type", "request_id"})
            await manager.stop(force=True)
        else:
            _require(kind == _STATUS and (msg.keys() == {"type"}
                     or (request and msg.keys() == {"type", "request_id"})))
        return manager.public_status()

    _require(request)
    if operation == "snapshot":
        _require(kind == _STATUS and msg.keys() == {"type", "request_id", "passive"}
                 and msg["passive"] is True)
        return _status(srv)

    view = _status(srv)
    _require(msg.get("expected_base_url") == view["base_url"])
    if operation == "review":
        _require(kind == _STATUS and msg.keys() == {"type", "request_id", "expected_base_url", "review"})
        action = msg["review"]
        target = _binding(srv, action, view)
        pending = Review(secrets.token_hex(32), request, action, view["base_url"],
                         time.monotonic() + _LIFETIME, target, viewed)
        socket._searxng_review = pending
        return {**view, "action": action, "review_id": pending.id, "expires_in_ms": _LIFETIME * 1000}

    _require(msg.keys() == {"type", "request_id", "expected_base_url", "review_id", "approved"}
             and type(msg["approved"]) is bool and isinstance(pending, Review)
             and pending.action == _ACTIONS[kind] and request != pending.request and viewed == pending.viewed
             and msg["review_id"] == pending.id and view["base_url"] == pending.base
             and time.monotonic() < pending.expires
             and _binding(srv, pending.action, view) == pending.target)
    if msg["approved"]:
        await _apply(srv, pending)
    return {**_status(srv), "action": pending.action, "review_id": pending.id, "approved": msg["approved"]}


async def respond(srv, socket, session, msg):
    operation = _operation(msg)
    request = msg.get("request_id")
    if (not isinstance(request, str) or not request.isprintable() or request.strip() != request
            or len(request.encode()) > 256):
        request = None
    try:
        reply = await _handle(srv, socket, session, msg, operation, request)
        ok = True
    except Exception:
        reply = {"ready": False, "running": False, "managed": False, "owned": False, "error": _INVALID}
        ok = False
    if operation != "legacy":
        reply.update(operation=operation, ok=ok)
    if request:
        reply["request_id"] = request
    await socket.send_json({"type": _STATUS, **reply})
    if ok and msg["type"] != _STATUS and (operation == "legacy" or reply.get("approved")):
        await srv.hub.broadcast(srv.require_runtime().tool_settings.state())
