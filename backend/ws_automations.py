"""WebSocket handlers for automations."""

from __future__ import annotations

from automation.store import (
    AutomationCreateConflict, AutomationModelRouteUnavailable,
    AutomationPersistenceError, require_worker_route,
)


def _automation_items(srv):
    """Return saved automations and any already-assigned worker identity.

    A read-only UI refresh must not create or pin runtime state.  The first
    actual run remains the assignment point for legacy definitions.
    """
    from session_catalog.profiles import is_action_surface
    from session_catalog.worker_surface import worker_runtime_id

    items = [dict(row) for row in (srv.automations.list() or ())]
    runtime = srv.require_runtime()
    runtimes = runtime.session_runtimes
    kernels = runtime.kernel
    for item in items:
        automation_id = str(item.get("id") or "")
        if not automation_id:
            continue
        runtime_id = worker_runtime_id("automation", automation_id)
        assignment_error = ""
        snapshot = {}
        try:
            snapshot = runtimes.snapshot(runtime_id)
        except Exception as exc:
            assignment_error = str(exc)[:300]
        kernel = (
            kernels.status(runtime_id)
            if snapshot
            else {"state": "absent", "generation": 0, "pid": None}
        )
        surface = str(snapshot.get("action_surface") or "")
        item["runtime"] = {
            "schema": "variant1.automation-runtime.v1",
            "runtime_id": runtime_id,
            "assignment_state": "pinned" if snapshot else "unassigned",
            "lifecycle_state": str(snapshot.get("lifecycle_state") or ""),
            "action_surface": surface,
            "trust_profile": str(snapshot.get("trust_profile") or ""),
            "graph_revision": str(snapshot.get("graph_revision") or ""),
            "catalog_release_id": str(snapshot.get("catalog_release_id") or ""),
            "busy": bool(snapshot.get("busy")),
            "mutation_enabled": False,
            "kernel": kernel,
            "warning": (
                "Trusted local Python — same-user runtime, not sandboxed."
                if is_action_surface(surface) else ""
            ),
            "error": assignment_error,
        }
    return items


def register(on):

    async def persistence_error(websocket, msg, action: str, *, code="automation_persistence_failed") -> None:
        await websocket.send_json({
            "type": "automation:error",
            "request_id": str(msg.get("request_id") or ""),
            "action": str(action),
            "error": code,
        })

    async def reviewed(websocket, msg, action):
        if any(key.startswith("expected_") or key in {
            "checked_definition", "definition_revision", "review", "review_id", "approved", "confirmed",
        } for key in msg):
            await persistence_error(websocket, msg, action, code="automation_confirmation_invalid")
            return True
        return False

    @on("automation:list")
    async def _automation_list(srv, websocket, session, msg):
        request_id = msg.get("request_id", "")
        await websocket.send_json({
            "type": "automations",
            "items": _automation_items(srv),
            **({"request_id": request_id} if isinstance(request_id, str) and request_id else {}),
        })

    @on("automations:history")
    async def _automation_history(srv, websocket, session, msg):
        await websocket.send_json({
            "type": "automations:history",
            "items": srv.automation_history.list(
                automation_id=str(msg.get("id") or msg.get("automation_id") or ""),
                limit=int(msg.get("limit") or 100),
            ),
            "count": srv.automation_history.count(),
        })

    @on("automation:add")
    async def _automation_add(srv, websocket, session, msg):
        if await reviewed(websocket, msg, "add"):
            return
        from model_runtime.context import (
            LocalAttachmentUnavailable, SessionModelRouteUnavailable, WorkerModelRouteUnavailable,
            session_model_route,
        )
        from ws_protocol import session_chat_id
        kwargs = {}
        try:
            kwargs["model_route"] = session_model_route(
                srv.require_runtime().sessions, session_chat_id(session), srv.router, for_worker=True,
            )
        except (LocalAttachmentUnavailable, WorkerModelRouteUnavailable):
            await persistence_error(websocket, msg, "add", code="automation_model_route_unavailable")
            return
        except SessionModelRouteUnavailable as exc:
            await persistence_error(websocket, msg, "add", code=exc.user_message)
            return
        if "misfire_policy" in msg:
            kwargs["misfire_policy"] = msg.get("misfire_policy")
        create_request_id = msg.get("create_request_id", "")
        if not isinstance(create_request_id, str) or len(create_request_id) > 128:
            await persistence_error(websocket, msg, "add", code="invalid_create_request_id")
            return
        if create_request_id:
            kwargs["create_request_id"] = create_request_id
        try:
            created = srv.automations.add(
                msg.get("name", ""),
                msg.get("prompt", ""),
                msg.get("trigger", {}) or {},
                bool(msg.get("enabled", True)),
                **kwargs,
            )
        except AutomationCreateConflict:
            await persistence_error(websocket, msg, "add", code="automation_create_conflict")
            return
        except ValueError as exc:
            await persistence_error(websocket, msg, "add", code=str(exc))
            return
        except AutomationPersistenceError:
            await persistence_error(websocket, msg, "add")
            return
        await websocket.send_json({
            "type": "automation:accepted",
            "request_id": str(msg.get("request_id") or ""),
            "action": "add",
            **({"id": created["id"], "create_request_id": create_request_id} if create_request_id else {}),
        })
        await srv.hub.broadcast({
            "type": "automations",
            "items": _automation_items(srv),
        })

    @on("automation:update")
    async def _automation_update(srv, websocket, session, msg):
        if await reviewed(websocket, msg, "update"):
            return
        keys = (
            "name", "prompt", "enabled", "trigger", "misfire_policy", "model_route",
        )
        try:
            if "model_route" in msg:
                from model_runtime.context import normalize_model_route
                require_worker_route(msg["model_route"])
                msg = {**msg, "model_route": normalize_model_route(srv.router, msg["model_route"])}
            updated = srv.automations.update(
                msg.get("id", ""),
                {key: msg[key] for key in keys if key in msg},
            )
        except ValueError as exc:
            await persistence_error(websocket, msg, "update", code=str(exc))
            return
        except AutomationPersistenceError:
            await persistence_error(websocket, msg, "update")
            return
        if not updated:
            await persistence_error(websocket, msg, "update", code="automation_not_found")
            return
        if "enabled" in msg and not bool(msg.get("enabled")):
            srv.require_runtime().workflows.cancel_automation(
                str(msg.get("id") or ""), reason="automation_disabled",
            )
        await websocket.send_json({
            "type": "automation:accepted",
            "request_id": str(msg.get("request_id") or ""),
            "action": "update",
        })
        await srv.hub.broadcast({
            "type": "automations",
            "items": _automation_items(srv),
        })

    @on("automation:remove")
    async def _automation_remove(srv, websocket, session, msg):
        if await reviewed(websocket, msg, "remove"):
            return
        automation_id = str(msg.get("id") or "")
        try:
            removed = srv.automations.remove(automation_id)
        except AutomationPersistenceError:
            await persistence_error(websocket, msg, "remove")
            return
        if not removed:
            await persistence_error(websocket, msg, "remove", code="automation_not_found")
            return
        srv.require_runtime().workflows.cancel_automation(
            automation_id, reason="automation_deleted",
        )
        delete_worker = srv.automation_ports().agent.delete_worker_runtime
        if callable(delete_worker):
            await delete_worker(source="automation", key=automation_id)
        await websocket.send_json({
            "type": "automation:accepted",
            "request_id": str(msg.get("request_id") or ""),
            "action": "remove",
        })
        await srv.hub.broadcast({
            "type": "automations",
            "items": _automation_items(srv),
        })

    @on("automation:run", "automation:run:get")
    async def _automation_run(srv, websocket, session, msg):
        if await reviewed(websocket, msg, "run"):
            return
        automation_id = str(msg.get("id") or "")
        lookup = msg.get("type") == "automation:run:get"
        key = msg.get("request_id", "")
        if (not isinstance(key, str) or len(key) > 256
                or ((lookup or "request_id" in msg) and not key.strip())):
            await persistence_error(websocket, msg, "run", code="invalid_request_id")
            return
        workflows = srv.require_runtime().workflows
        try:
            job = workflows.manual_automation_job(automation_id, key) if key else None
            if job is None and not lookup:
                task = srv.automations.get(automation_id)
                if not task:
                    await persistence_error(websocket, msg, "run", code="automation_not_found")
                    return
                await workflows.run_automation(
                    task, trigger_source="manual", **({"request_id": key} if key else {}),
                )
                if key:
                    job = workflows.manual_automation_job(automation_id, key)
        except AutomationModelRouteUnavailable as exc:
            await persistence_error(websocket, msg, "run", code=str(exc))
            return
        except Exception:
            await persistence_error(websocket, msg, "run", code="automation_run_unknown")
            return
        if key:
            if job is None:
                await persistence_error(websocket, msg, "run", code="automation_run_unknown")
                return
            await websocket.send_json({
                "type": "automation:accepted", "action": "run", "id": automation_id,
                "request_id": key, "job_id": job.job_id, "status": job.status,
            })
            return
        await websocket.send_json({
            "type": "automations",
            "items": _automation_items(srv),
        })
