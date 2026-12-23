"""Main-window checks and lifecycle consent use the same exact saved service."""

import json
import re
from uuid import uuid4

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.integrations.test_searxng import endpoint
from tests.browser.test_web import command, tools

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")


def control(ws, operation, *, ok=True, verb="status", **fields):
    request = fields.pop("request_id", uuid4().hex)
    ws.send(json.dumps({"type": "searxng:" + verb, "request_id": request, **fields}))
    result = frame(ws, "searxng:status", request_id=request)
    assert result["operation"] == operation and result["ok"] is ok, result
    assert "fixture-private" not in json.dumps(result)
    if not ok:
        assert result["error"] and "review_id" not in result
    return result


def review(ws, base):
    state = control(ws, "review", review="check", expected_base_url=base)
    assert state["action"] == "check" and state["base_url"] == base
    assert re.fullmatch(r"[0-9a-f]{64}", state["review_id"])
    assert 0 < state["expires_in_ms"] <= 120_000
    assert state["allowed_actions"] == ["check"] and not state["managed"]
    return {"review_id": state["review_id"], "expected_base_url": base, "approved": True}


def test_reviewed_checks_contact_only_the_displayed_local_address_once(tmp_path, endpoint):
    url, requests, path = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert tools(ws)["searxng_review"] is True
        assert control(ws, "snapshot", passive=True)["allowed_actions"] == []
        command(ws, "set", "local", provider="searxng")
        saved = path.read_bytes()
        initial = control(ws, "snapshot", passive=True)
        assert initial["allowed_actions"] == ["check"] and not initial["ready"]
        for action in ("start", "stop"):
            control(ws, "review", ok=False, review=action, expected_base_url=url)
        control(ws, "review", ok=False, review="check", expected_base_url=url + "/fixture-private")
        pending = review(ws, url)
        decline = control(ws, "decision", **(pending | {"approved": False}))
        assert decline["approved"] is False and decline["review_id"] == pending["review_id"]
        control(ws, "decision", ok=False, **pending)
        pending = review(ws, url)
        with host.ws() as other:
            assert frame(other, "hello")["searxng_review"] is True
            control(other, "decision", ok=False, **pending)
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as child:
            assert frame(child, "hello")["searxng_review"] is False
            control(child, "snapshot", ok=False, passive=True)
            control(child, "decision", ok=False, **pending)
        assert not requests
        result = control(ws, "decision", **pending)
        assert result["action"] == "check" and result["approved"] and result["ready"]
        assert result["review_id"] == pending["review_id"] and result["base_url"] == url
        assert requests == [("/config", None)]
        control(ws, "decision", ok=False, **pending)
        assert control(ws, "snapshot", passive=True)["ready"]
        host.shutdown()
    assert requests == [("/config", None)] and path.read_bytes() == saved
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        assert frame(ws, "hello")["searxng_review"] is False
        assert tools(ws)["searxng_review"] is False
        control(ws, "snapshot", ok=False, passive=True)
        control(ws, "review", ok=False, review="check", expected_base_url=url)
        control(ws, "decision", ok=False, **pending)
        host.shutdown()
    assert requests == [("/config", None)] and path.read_bytes() == saved


def test_changed_target_or_action_consumes_the_review_and_never_replays(tmp_path, endpoint):
    url, requests, path = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command(ws, "set", "local", provider="searxng")
        for bad in (
            {"expected_base_url": url + "/fixture-private"}, {"verb": "start"},
            {"verb": "stop"}, {"approved": 1}, {"extra": True},
        ):
            pending = review(ws, url)
            control(ws, "decision", ok=False, **(pending | bad))
            control(ws, "decision", ok=False, **pending)
        pending = review(ws, url)
        control(ws, "snapshot", passive=True)
        control(ws, "decision", ok=False, **pending)
        pending = review(ws, url)
        command(ws, "set", "disable", provider="disabled")
        command(ws, "set", "reopen", provider="searxng")
        control(ws, "decision", ok=False, **pending)
        pending = review(ws, url)
        path.write_text(json.dumps(json.loads(path.read_bytes()) | {"edit": True}))
        control(ws, "decision", ok=False, **pending)
        assert not requests
        host.shutdown()
