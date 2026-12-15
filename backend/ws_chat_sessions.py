"""WebSocket handlers for durable chat session CRUD and search."""

import asyncio
import logging

from ws_session_settings import mark_settings_applied, session_settings_command
from ws_transport import transport_disconnected

_NO_SESSION = object()
_LOG = logging.getLogger(__name__)

def _chat_runtime(srv):
    return srv.require_runtime().chat


def _sessions(srv):
    return srv.require_runtime().sessions


def _bind_runtime_attachment(srv, websocket, session, sid: str) -> None:
    runtimes = srv.require_runtime().session_runtimes
    if runtimes is not None and sid:
        runtimes.attach(
            sid,
            getattr(session, "attachment_id", ""),
            session,
            websocket,
        )


def _mutation_route(srv, sid: str) -> dict[str, str]:
    """Resolve the server-owned model route used to qualify mutation."""

    from model_runtime.context import (
        model_route_support_coordinates,
        session_model_route,
    )

    route = session_model_route(_sessions(srv), sid, srv.router)
    return model_route_support_coordinates(srv.router, route)


def _refresh_request(msg: dict) -> dict:
    request_id = msg.get("request_id")
    return {"request_id": request_id[:200]} if isinstance(request_id, str) and request_id else {}


def _handoff_review(srv, websocket, session, msg, runtime=None):
    from session_catalog.profiles import is_action_surface

    sid, request_id = msg.get("id"), msg.get("request_id")
    if (not isinstance(sid, str) or not sid or sid != sid.strip()
            or not isinstance(request_id, str) or not request_id.strip() or len(request_id) > 200
            or getattr(session, "view_role", None) != "main"
            or getattr(session, "viewed_session_id", None) != sid
            or not any(ws is websocket for ws in getattr(getattr(srv, "hub", None), "active", ()))):
        return None

    def blocked(reason):
        return {"required": True, "recoverable": False, "reason": reason}

    installed = srv.require_runtime()
    runtimes = installed.session_runtimes
    try:
        if (not installed.sessions.has_session(sid)
                or not any(ws is websocket for ws in runtimes.attached_transports(sid))):
            return None
        status = installed.catalog.native_handoff_status(sid)
        if status["required"] is not True:
            return None
        if status["chat_id"] != sid or status["matches"] is not True:
            return blocked("witness_mismatch")
        if runtime is None:
            runtime = runtimes.snapshot(sid)
        if (runtime.get("chat_id") != sid or runtime.get("lifecycle_state") != "active"
                or not is_action_surface(runtime.get("action_surface"))
                or runtime.get("trust_profile") != "trusted-local.v1"
                or runtime.get("catalog_release_id") != status["catalog_release_id"]
                or runtime.get("version") != status["runtime_version"]
                or type(status["runtime_version"]) is not int
                or not 0 < status["runtime_version"] < 2 ** 53
                or not isinstance(status["catalog_release_id"], str)
                or not status["clear_nonce"]):
            return blocked("unavailable")
        if runtimes.is_busy(sid) or runtimes.configuration_pending(sid) or runtimes.chat_closing(sid):
            return blocked("runtime_busy")
        kernel = runtime.get("kernel") or installed.kernel.status(sid)
        if (runtimes.kernel_lease(sid) is not None or kernel.get("state") != "absent"
                or kernel.get("pid") is not None):
            return blocked("kernel_open")
        return {
            "required": True, "recoverable": True, "reason": "",
            "clear_nonce": status["clear_nonce"],
            "catalog_release_id": status["catalog_release_id"],
            "runtime_version": status["runtime_version"],
        }
    except Exception:
        return blocked("unavailable")


async def _recover_native_handoff(srv, websocket, session, msg):
    sid = msg.get("id") if isinstance(msg.get("id"), str) else ""
    reply = {
        "type": "chat:runtime:action:rejected", "action": "recover_native_handoff",
        "id": sid, "request_id": _refresh_request(msg).get("request_id", ""),
    }
    if msg.get("action") != reply["action"] or msg.get("confirm") is not True:
        reply["error"] = "confirmation_required"
    elif (set(msg) - {"type", "action", "confirm", "id", "request_id",
                      "expected_release_id", "expected_runtime_version", "expected_native_clear_nonce"}
          or type(msg.get("expected_runtime_version")) is not int
          or not isinstance(msg.get("expected_release_id"), str)
          or not isinstance(msg.get("expected_native_clear_nonce"), str)
          or not msg["expected_native_clear_nonce"]):
        reply["error"] = "invalid_request"
    else:
        review = _handoff_review(srv, websocket, session, msg)
        if not review or not review["recoverable"]:
            reply["error"] = review["reason"] if review else "handoff_unavailable"
        elif (msg["expected_native_clear_nonce"] != review["clear_nonce"]
              or msg["expected_runtime_version"] != review["runtime_version"]
              or msg["expected_release_id"] != review["catalog_release_id"]):
            reply["error"] = "witness_mismatch"
        else:
            try:
                outcome = await srv.require_runtime().catalog.structural_rebase(
                    sid, expected_native_clear_nonce=review["clear_nonce"],
                    expected_runtime_version=review["runtime_version"],
                    expected_release_id=review["catalog_release_id"],
                )
                reply["outcome"] = {key: outcome[key] for key in (
                    "native_clear_acknowledged", "mutation_state_discarded", "catalog_release_id",
                    "mount_revision", "kernel_generation",
                )}
                reply["type"] = "chat:runtime:action:done"
            except Exception:
                reply["error"] = "handoff_unconfirmed"
    await websocket.send_json(reply)


def _context_payload(srv, sid: str) -> dict:
    from model_runtime.context import model_route_configured, session_model_route
    from session_context import context_limit_for_router, latest_session_context
    from session_projection import current_projection, projection_model_route

    route = session_model_route(_sessions(srv), sid, srv.router)
    projected, _ = current_projection(
        _sessions(srv), sid, model_route=projection_model_route(srv.router, _sessions(srv), sid, selected=route),
        snapshot_store=getattr(getattr(srv.require_runtime(), "session_runtimes", None), "snapshot_store", None),
    )
    snapshot = srv.router.model_request_manifest_snapshot()
    context = latest_session_context(
        snapshot,
        sid,
        context_limit_tokens=context_limit_for_router(srv.router, route),
        route=route,
        projected_messages=projected,
    )
    context["model_configured"] = model_route_configured(srv.router, route)
    return context


def _runtime_payload(srv, sid: str, installed) -> dict:
    from session_catalog.profiles import is_action_surface

    runtimes = installed.session_runtimes
    kernels = installed.kernel
    try:
        runtime = runtimes.snapshot(sid) if runtimes is not None else {}
    except Exception as exc:
        runtime = {"error": str(exc)}
    if runtime:
        runtime = dict(runtime)
        runtime["input_queue"] = runtimes.queue_snapshot(sid)
        runtime["kernel"] = (
            kernels.status(sid) if kernels is not None
            else {"state": "absent", "generation": 0, "pid": None}
        )
        surface = str(runtime.get("action_surface") or "")
        runtime["warning"] = (
            "Trusted local Python — same-user runtime, not sandboxed."
            if is_action_surface(surface) else ""
        )
        if is_action_surface(surface):
            catalog = installed.catalog
            if catalog is not None:
                try:
                    mutation = catalog.mutation_authority.mutation_toggle_status(
                        sid, **_mutation_route(srv, sid)
                    )
                    if any(isinstance(item, dict) and item.get("code") == "native_handoff_required"
                           for item in mutation.get("blockers") or ()):
                        runtime["native_handoff_required"] = True
                    runtime["mutation_enabled"] = bool(mutation.get("enabled"))
                    runtime["mutation_effective_enabled"] = bool(
                        mutation.get("effective_enabled")
                    )
                    runtime["mutation_authority_revision"] = int(
                        mutation.get("authority_revision") or 0
                    )
                    runtime["mutation_toggle_available"] = bool(
                        mutation.get("available")
                    )
                    runtime["mutation_toggle_locked"] = bool(mutation.get("locked"))
                    runtime["mutation_toggle_reason"] = str(
                        mutation.get("reason") or ""
                    )[:500]
                except Exception as exc:
                    runtime["mutation_enabled"] = bool(
                        runtime.get("mutation_write_enabled", False)
                    )
                    runtime["mutation_effective_enabled"] = False
                    runtime["mutation_authority_revision"] = int(
                        runtime.get("mutation_authority_revision") or 0
                    )
                    runtime["mutation_toggle_available"] = False
                    runtime["mutation_toggle_locked"] = True
                    runtime["mutation_toggle_reason"] = str(exc)[:500]
                try:
                    document, _refs = catalog.namespace_document(sid)
                    mutation_status = dict(
                        (document.get("mutation") or {}).get("status") or {}
                    )
                    probation = {
                        str(row.get("slot_id") or ""): dict(row)
                        for row in (mutation_status.get("probation") or ())
                        if isinstance(row, dict)
                    }
                    runtime["active_slots"] = [
                        {
                            "slot_id": str(row.get("slot_id") or ""),
                            "slot_version": int(row.get("version") or 0),
                            "draft_id": str(row.get("draft_id") or ""),
                            "probation": probation.get(
                                str(row.get("slot_id") or ""), {}
                            ),
                        }
                        for row in (mutation_status.get("active") or ())
                        if isinstance(row, dict)
                    ]
                except Exception as exc:
                    runtime["catalog_status_error"] = str(exc)[:240]
                if getattr(catalog, "children", None) is not None:
                    try:
                        children = catalog.children.list(sid, limit=100)
                    except Exception:
                        children = []
                    runtime["children"] = {
                        "total": len(children),
                        "active": sum(
                            1 for row in children
                            if str(row.get("status") or "") in {"queued", "running", "cancelling"}
                        ),
                    }
    return runtime or {}


def _session_payload(srv, sid: str, *, stored=_NO_SESSION):
    if stored is _NO_SESSION:
        stored = _sessions(srv).get_session(sid)
    if stored is None:
        return None
    payload = dict(stored)
    installed = srv.require_runtime()
    runtime = _runtime_payload(srv, sid, installed)
    if runtime:
        payload["runtime"] = runtime
    active_run_id = str(runtime.get("active_run_id") or "")
    if active_run_id:
        project_inputs = getattr(installed.session_runtimes, "active_input_projection", None)
        if callable(project_inputs):
            try:
                inputs = project_inputs(sid)
            except Exception:
                inputs = None
                payload["active_inputs_error"] = "unavailable"
            if inputs and inputs["run_id"] == active_run_id and inputs["admission_id"] == runtime.get("active_admission_id"):
                payload["active_inputs"] = inputs
        from observability.activity import run_snapshot

        snapshot = run_snapshot(sid, active_run_id, str(runtime.get("active_admission_id") or ""))
        if snapshot is not None:
            payload["run_snapshot"] = snapshot
    if installed.session_control is not None:
        payload["session_controls"] = installed.session_control.snapshot()
    return payload


def register(on):
    @on("session:settings:get")
    async def _session_settings_get(srv, websocket, session, msg):
        from model_runtime.context import SessionModelRouteUnavailable, session_model_route
        sid = str(msg.get("session_id") or msg.get("id") or "").strip() or _chat_runtime(srv).viewed_session_id(session)
        response = {"type":"session:settings:snapshot", "request_id":str(msg.get("request_id") or "")[:512],
                    "session_id":sid, "pending":False, "route":None}
        if not _sessions(srv).has_session(sid):
            response["error"] = "unknown_session"
        else:
            registry = srv.require_runtime().session_runtimes
            response["pending"] = registry.configuration_pending(sid)
            try:
                response["route"] = session_model_route(_sessions(srv), sid, srv.router)
            except SessionModelRouteUnavailable as exc:
                response["error"] = exc.user_message
        await websocket.send_json(response)

    @on("chat:context")
    async def _chat_context(srv, websocket, session, msg):
        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        await websocket.send_json({**_context_payload(srv, sid), **_refresh_request(msg)})

    @on("chat:project:set")
    async def _chat_project_set(srv, websocket, session, msg):
        chat_id = str(msg.get("chat_id") or "").strip()
        request_id = str(msg.get("request_id") or "").strip()[:512]
        response = {
            "type": "chat:project:result",
            "chat_id": chat_id,
            "request_id": request_id,
            "ok": False,
            "project": None,
        }
        try:
            if "expected_project_revision" in msg:
                error = ValueError("This project review requires the native host.")
                error.code = "project_review_stale"
                raise error
            if not chat_id or not _sessions(srv).has_session(chat_id):
                error = ValueError("unknown chat session")
                error.code = "unknown_chat"
                raise error
            response.update(_sessions(srv).set_project_snapshot(chat_id, msg.get("root")))
            response["ok"] = True
        except Exception as exc:
            response["error"] = {
                "code": str(getattr(exc, "code", "project_update_failed")),
                "message": str(exc),
            }
            await websocket.send_json(response)
            return
        await websocket.send_json(response)
        try:
            await srv.hub.broadcast(_chat_runtime(srv).sessions_message())
        except Exception as exc:
            print(
                f"[chat] project list broadcast failed after commit: {exc}",
                flush=True,
            )

    @on("model:options")
    async def _model_options(srv, websocket, session, msg):
        from model_options import model_options

        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        request_id = str(msg.get("request_id") or "")[:160]
        try:
            payload = await model_options(
                srv,
                sid,
                request_id=request_id,
                refresh=bool(msg.get("refresh")),
            )
        except Exception:
            await websocket.send_json({
                "type": "model:options:error",
                "request_id": request_id,
                "session_id": sid,
                "error": "Could not load the model catalog.",
            })
            return
        payload["local_default_guard"] = getattr(session, "view_role", "main") == "main"
        await websocket.send_json(payload)

    @on("reasoning:effort:set")
    @session_settings_command("reasoning:effort:set")
    async def _reasoning_effort_set(srv, websocket, session, msg):
        from model_runtime.context import session_model_route

        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        effort = str(msg.get("effort") or "").strip().lower()
        from ws_protocol import chat_is_busy
        if chat_is_busy(srv.require_runtime(), session, sid):
            await websocket.send_json({
                "type": "error",
                "code": "session_busy_reasoning_change",
                "error": "Wait for the active turn to finish before changing reasoning effort.",
            })
            return
        if not sid or not _sessions(srv).has_session(sid):
            await websocket.send_json({
                "type": "error", "code": "unknown_session",
                "error": "Cannot change reasoning for an unknown chat session.",
            })
            return
        route = session_model_route(_sessions(srv), sid, srv.router)
        choices = tuple(route.get("reasoning_efforts") or ())
        if effort not in choices:
            await websocket.send_json({
                "type": "error", "code": "unsupported_reasoning_effort",
                "error": "This model does not support that reasoning effort.",
            })
            return
        route["reasoning_effort"] = effort
        if not _sessions(srv).set_model_route(sid, route):
            await websocket.send_json({
                "type": "error", "code": "reasoning_change_failed",
                "error": "Could not save the session reasoning effort.",
            })
            return
        mark_settings_applied(websocket)
        await websocket.send_json(_context_payload(srv, sid))

    @on("chat:sessions")
    async def _chat_sessions(srv, websocket, session, msg):
        await websocket.send_json(await asyncio.to_thread(_chat_runtime(srv).sessions_message))

    @on("chat:session:get")
    async def _chat_session_get(srv, websocket, session, msg):
        sid = msg.get("id") or _chat_runtime(srv).viewed_session_id(session)
        sess = await asyncio.to_thread(_sessions(srv).get_session, sid)
        await websocket.send_json({
            "type": "chat:session",
            "session": _session_payload(srv, sid, stored=sess),
        })

    @on("chat:session:new")
    async def _chat_session_new(srv, websocket, session, msg):
        from model_runtime.context import session_model_route

        try:
            sid = _sessions(srv).create_session(request_id=str(msg.get("request_id") or ""))
            session_model_route(_sessions(srv), sid, srv.router, new_chat=True)
        except Exception as exc:
            await websocket.send_json({
                "type": "chat:new:result", "request_id": str(msg.get("request_id") or "")[:512],
                "requested_id": "", "effective_id": str(session.viewed_session_id or ""),
                "status": "rejected", "error": str(exc),
            })
            return
        session.viewed_session_id = sid
        _bind_runtime_attachment(srv, websocket, session, sid)
        await srv.hub.broadcast(_chat_runtime(srv).sessions_message())
        await websocket.send_json({"type": "chat:session",
            "session": _session_payload(srv, sid),
            **({"navigation": {"request_id": str(msg["request_id"])[:512],
                 "requested_id": "", "effective_id": sid, "status": "created"}}
               if msg.get("request_id") else {})})

    @on("chat:session:switch")
    async def _chat_session_switch(srv, websocket, session, msg):
        requested_id = str(msg.get("id") or "")
        request_id = str(msg.get("request_id") or "")[:200]
        if str(getattr(session, "view_role", "main") or "main") == "detached_chat":
            pinned_id = str(getattr(session, "viewed_session_id", "") or "")
            if requested_id != pinned_id or not _sessions(srv).has_session(pinned_id):
                await websocket.send_json({
                    "type": "chat:switch:result",
                    "request_id": request_id,
                    "requested_id": requested_id,
                    "effective_id": pinned_id,
                    "status": "rejected",
                    "error": "detached_chat_owner_mismatch",
                })
                return
            _bind_runtime_attachment(srv, websocket, session, pinned_id)
            await websocket.send_json({
                "type": "chat:session",
                "session": _session_payload(srv, pinned_id),
                "navigation": {
                    "request_id": request_id,
                    "requested_id": requested_id,
                    "effective_id": pinned_id,
                    "status": "switched",
                },
            })
            return
        try:
            sid = _sessions(srv).set_active(requested_id)
        except Exception as exc:
            await websocket.send_json({
                "type": "chat:switch:result", "request_id": request_id,
                "requested_id": requested_id,
                "effective_id": str(session.viewed_session_id or ""),
                "status": "rejected", "error": str(exc),
            })
            return
        session.viewed_session_id = sid
        _bind_runtime_attachment(srv, websocket, session, sid)
        await srv.hub.broadcast(_chat_runtime(srv).sessions_message())
        await websocket.send_json({
            "type": "chat:session", "session": _session_payload(srv, sid),
            "navigation": {"request_id": request_id, "requested_id": requested_id,
                           "effective_id": sid,
                           "status": "switched" if sid == requested_id else "fallback"},
        })

    @on("chat:session:rename")
    async def _chat_session_rename(srv, websocket, session, msg):
        _sessions(srv).rename(str(msg.get("id") or ""), str(msg.get("title") or ""))
        await srv.hub.broadcast(_chat_runtime(srv).sessions_message())

    @on("chat:session:delete")
    async def _chat_session_delete(srv, websocket, session, msg):
        sid = str(msg.get("id") or "").strip()
        request_id = str(msg.get("request_id") or "")[:512]
        if any(key in {"review_id", "approved", "review", "confirmed", "affected", "scope"}
               or key.startswith("expected_") for key in msg):
            await websocket.send_json({
                "type": "chat:session:error", "operation": "chat:session:delete",
                "session_id": sid, "request_id": request_id,
                "error": "Could not delete this conversation. Refresh the chat list.",
            })
            return
        installed = srv.require_runtime()
        sessions = installed.sessions
        fallback = ""
        error = ""
        try:
            if not sessions.has_session(sid):
                error = "unknown session"
            else:
                try:
                    fallback = await installed.session_runtimes.tombstone_chat_owner(sid, sessions)
                except Exception:
                    _LOG.exception("Conversation deletion did not finish normally")
                    if sessions.has_session(sid):
                        error = "Could not delete that conversation"
        except Exception:
            _LOG.exception("Could not verify conversation deletion")
            error = "Could not confirm conversation deletion. Refresh the chat list."
        if error:
            await websocket.send_json({
                "type": "chat:session:error", "operation": "chat:session:delete",
                "session_id": sid, "request_id": request_id, "error": error,
            })
            return
        deleted = {"type": "chat:session:deleted", "id": sid, "session_id": sid}
        try:
            if request_id:
                await websocket.send_json({**deleted, "request_id": request_id})
        finally:
            await srv.hub.broadcast(deleted)
        try:
            if session.viewed_session_id == sid:
                session.viewed_session_id = fallback or sessions.get_active()
                _bind_runtime_attachment(srv, websocket, session, session.viewed_session_id)
            await srv.hub.broadcast(installed.chat.sessions_message())
            await websocket.send_json({
                "type": "chat:session",
                "session": _session_payload(srv, installed.chat.viewed_session_id(session)),
            })
        except Exception as exc:
            if transport_disconnected(exc):
                raise
            _LOG.exception("Could not refresh conversation views after deletion")

    @on("chat:session:pin")
    async def _chat_session_pin(srv, websocket, session, msg):
        _sessions(srv).set_flag(str(msg.get("id") or ""), pinned=bool(msg.get("value")))
        await srv.hub.broadcast(_chat_runtime(srv).sessions_message())

    @on("chat:session:archive")
    async def _chat_session_archive(srv, websocket, session, msg):
        _sessions(srv).set_flag(str(msg.get("id") or ""), archived=bool(msg.get("value")))
        await srv.hub.broadcast(_chat_runtime(srv).sessions_message())

    @on("chat:session:annotate")
    async def _chat_session_annotate(srv, websocket, session, msg):
        """Attach the STEPS strip to the last assistant message.

        The Deck finishes a turn with a rich step list that only lived in memory;
        this makes it durable so section/session switches keep the expander.
        Does not rebroadcast the full session (avoids wiping the live transcript).
        """
        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        annotation_meta = {
            "id": sid, "run_id": str(msg.get("run_id") or "")[:512],
            "request_id": str(msg.get("request_id") or "")[:96],
        }
        if not sid or not _sessions(srv).has_session(sid):
            await websocket.send_json({
                "type": "chat:session:annotated", "ok": False, **annotation_meta,
                "error": "unknown session",
            })
            return
        steps = msg.get("steps") if "steps" in msg else None
        receipt = msg.get("receipt") if "receipt" in msg else None
        if steps is None and receipt is None:
            await websocket.send_json({"type": "chat:session:annotated", "ok": True, **annotation_meta})
            return
        saved = await asyncio.to_thread(
            _sessions(srv).save_last_assistant_annotation, sid,
            steps=steps, receipt=receipt if isinstance(receipt, dict) else None,
            run_id=str(msg.get("run_id") or "").strip(),
        )
        if not saved:
            await websocket.send_json({
                "type": "chat:session:annotated", "ok": False, **annotation_meta,
                "error": "could not annotate session",
            })
            return
        await websocket.send_json({
            "type": "chat:session:annotated",
            "ok": True,
            **annotation_meta,
        })

    @on("chat:runtime:get")
    async def _chat_runtime_get(srv, websocket, session, msg):
        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        installed = srv.require_runtime()
        runtime = _runtime_payload(srv, sid, installed) if installed.sessions.has_session(sid) else {}
        if runtime:
            review = _handoff_review(srv, websocket, session, msg, runtime)
            if review:
                runtime["native_handoff"] = review
        await websocket.send_json({
            "type": "chat:runtime",
            "id": sid,
            "runtime": runtime,
            **_refresh_request(msg),
        })

    @on("chat:execution:get")
    async def _chat_execution_get(srv, websocket, session, msg):
        """Read-only liveness/result reconciliation without transcript hydration."""
        sid = str(msg.get('session_id') or '')
        request_id = str(msg.get('request_id') or '')[:512]
        ticket_id = msg.get("ticket_id")
        ticket_fields = {}
        if isinstance(ticket_id, str) and 0 < len(ticket_id) <= 96:
            ticket_fields = {"ticket_id": ticket_id, "submission": {"ticket_id": ticket_id, "status": "unknown"}}
        if not sid or not request_id or not _sessions(srv).has_session(sid):
            await websocket.send_json({'type': 'chat:execution', 'session_id': sid,
                                       'request_id': request_id, 'error': 'unknown_session', **ticket_fields})
            return
        runtimes = srv.require_runtime().session_runtimes
        observed_run = str(msg.get('run_id') or '')[:512]
        observed_admission = str(msg.get('admission_id') or '')[:512]
        call_ids = msg.get('call_ids') if isinstance(msg.get('call_ids'), list) else []
        calls = runtimes.repository.outer_tool_results(sid, observed_run, call_ids)
        runtime = runtimes.snapshot(sid)
        settlement = (runtimes.repository.get_run_settlement(sid, run_id=observed_run,
                                                            admission_id=observed_admission)
                      if observed_run and observed_admission else None)
        if not runtime:
            await websocket.send_json({'type': 'chat:execution', 'session_id': sid,
                                       'request_id': request_id, 'error': 'runtime_unavailable', **ticket_fields})
            return
        if ticket_fields:
            ticket_fields["submission"] = runtimes.submission_observation(sid, ticket_id, connection_id=session.attachment_id)
        await websocket.send_json({'type': 'chat:execution', 'session_id': sid,
            'request_id': request_id, 'observed_run_id': observed_run,
            **ticket_fields,
            'observed_admission_id': observed_admission,
            'busy': runtime.get('busy', False),
            'active_run_id': runtime.get('active_run_id', ''),
            'active_admission_id': runtime.get('active_admission_id', ''),
            'queue': runtimes.queue_snapshot(sid), 'calls': calls, 'settlement': settlement})

    @on("chat:runtime:action")
    async def _chat_runtime_action(srv, websocket, session, msg):
        action = str(msg.get("action") or "").strip()
        if action == "recover_native_handoff":
            await _recover_native_handoff(srv, websocket, session, msg)
            return
        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        try:
            if action == "stop_cell":
                runtimes = srv.require_runtime().session_runtimes
                goals = getattr(srv.require_runtime(), "goals", None)
                owner = runtimes.active_run_owner(sid)
                if owner is not None:
                    request_interrupt = getattr(owner[0], "request_interrupt", None)
                    if callable(request_interrupt):
                        request_interrupt()
                task = runtimes.cancel_active_run(sid)
                goal_pause = (
                    await goals.pause_for_stop_async(sid) if goals is not None else {"status": "inactive"}
                )
                outcome = {"cancel_requested": task is not None, "goal_pause": goal_pause}
            elif action in {"restart_kernel", "stop_kernel"}:
                closed = await srv.require_runtime().kernel.close_chat(
                    sid, reason="explicit_" + action
                )
                outcome = {"kernel_closed": bool(closed)}
            elif action == "reset_session_tools":
                outcome = srv.require_runtime().catalog.reset(sid)
            else:
                raise ValueError(f"unknown chat runtime action: {action!r}")
            await websocket.send_json({
                "type": "chat:runtime:action:done",
                "id": sid,
                "action": action,
                "outcome": outcome,
            })
            await websocket.send_json({
                "type": "chat:session",
                "session": _session_payload(srv, sid),
            })
        except Exception as exc:
            await websocket.send_json({
                "type": "chat:session:error", "error": str(exc),
            })

    @on("chat:runtime:mutation:set")
    async def _chat_runtime_mutation_set(srv, websocket, session, msg):
        sid = str(msg.get("id") or "") or _chat_runtime(srv).viewed_session_id(session)
        request_id = str(msg.get("request_id") or "")[:200]
        requested_enabled = msg.get("enabled")
        expected_revision = msg.get("expected_revision")
        if not sid or not _sessions(srv).has_session(sid):
            await websocket.send_json({
                "type": "chat:runtime:mutation:set:rejected",
                "id": sid,
                "enabled": (
                    requested_enabled if isinstance(requested_enabled, bool) else False
                ),
                "request_id": request_id,
                "error": "unknown session",
            })
            return
        try:
            if not isinstance(requested_enabled, bool):
                raise ValueError("mutation enabled must be a boolean")
            if (
                isinstance(expected_revision, bool)
                or not isinstance(expected_revision, int)
                or expected_revision < 0
            ):
                raise ValueError(
                    "mutation expected_revision must be a non-negative integer"
                )
            enabled = requested_enabled
            result = srv.require_runtime().catalog.mutation_authority.set_mutation(
                sid,
                enabled=enabled,
                expected_revision=expected_revision,
                actor="chat_composer:user",
                **_mutation_route(srv, sid),
            )
            try:
                status = (
                    srv.require_runtime().catalog.mutation_authority.mutation_toggle_status(
                        sid,
                        **_mutation_route(srv, sid),
                    )
                )
            except Exception as status_error:
                print(
                    "[chat] mutation status projection failed after commit: "
                    f"{status_error}",
                    flush=True,
                )
                status = {
                    "enabled": bool(result.get("mutation_enabled")),
                    "effective_enabled": False,
                    "authority_revision": int(
                        result.get("authority_revision") or 0
                    ),
                }
            await websocket.send_json({
                "type": "chat:runtime:mutation:set:done",
                "id": sid,
                "enabled": bool(
                    result.get("mutation_enabled")
                    if isinstance(result.get("mutation_enabled"), bool)
                    else status.get("enabled")
                ),
                "effective_enabled": bool(status.get("effective_enabled")),
                "request_id": request_id,
                "authority_revision": int(
                    status.get("authority_revision")
                    or result.get("authority_revision")
                    or 0
                ),
                "result": result,
            })
            snapshot = {
                "type": "chat:session",
                "session": _session_payload(srv, sid),
            }
            runtimes = srv.require_runtime().session_runtimes
            transports = runtimes.attached_transports(sid)
            for transport in transports:
                try:
                    await transport.send_json(snapshot)
                except Exception as delivery_error:
                    print(
                        "[chat] mutation session delivery failed: "
                        f"{delivery_error}",
                        flush=True,
                    )
        except Exception as exc:
            await websocket.send_json({
                "type": "chat:runtime:mutation:set:rejected",
                "id": sid,
                "enabled": (
                    requested_enabled if isinstance(requested_enabled, bool) else False
                ),
                "request_id": request_id,
                "error": str(exc),
            })
            await websocket.send_json({
                "type": "chat:session",
                "session": _session_payload(srv, sid),
            })

    @on("chat:search")
    async def _chat_search(srv, websocket, session, msg):
        query = str(msg.get("query") or "")
        try:
            limit = max(1, min(30, int(msg.get("limit") or 12)))
        except (TypeError, ValueError):
            limit = 12
        pinned = (str(session.viewed_session_id or "")
                  if getattr(session, "view_role", "main") == "detached_chat" else None)
        items = await asyncio.to_thread(
            _sessions(srv).search, query, limit=limit, pinned_chat_id=pinned,
        ) if query.strip() else []
        reply = {"type": "chat:search:results", "query": query, "items": items}
        key = msg.get("request_id")
        if isinstance(key, str) and 0 < len(key) <= 512:
            reply["request_id"] = key
        await websocket.send_json(reply)

    @on("chat:history:around")
    async def _history_around(srv, websocket, session, msg):
        sid = str(msg.get("session_id") or "")
        request = str(msg.get("request_id") or "")[:512]
        node = str(msg.get("node_id") or "")
        window = (await asyncio.to_thread(_sessions(srv).history_window, sid, node, query=msg.get("query"))
                  if sid and request and 0 < len(node) <= 512 else None)
        if window and "expected_branch_id" in msg:
            branch = msg["expected_branch_id"]
            if not isinstance(branch, str) or not branch or branch != window["branch_id"]:
                window = None
        await websocket.send_json({"type": "chat:history:window", "session_id": sid, "request_id": request,
            "node_id": node[:512], **(window or {"messages": [], "error": "history_node_unavailable"})})
