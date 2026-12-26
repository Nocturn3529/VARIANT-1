"""Chat-only model accounts may not authorize background work."""

import json
import os
from pathlib import Path

import pytest

from tests.browser.test_webhooks import create
from tests.host.test_credentials import MODEL, options, selected
from tests.host.test_host import BINARY, frame, native_session, provider, running
from tests.models import test_google as google
from tests.models.test_subscription import CHATGPT, GLOBAL as MINIMAX_OAUTH, bootstrap
from tests.profiles.test_profile_trial import _jobs
from tests.tools import test_workspace as workspace


pytestmark = pytest.mark.skipif(not BINARY or os.name == "nt", reason="requires source host and Fernet")


@pytest.fixture
def plan_profile(tmp_path, provider, selected):
    """Pair a chat-only plan with a delegable loopback model in the same profile."""
    from cryptography.fernet import Fernet

    path, data = bootstrap(tmp_path, selected)
    store = Fernet(Path(selected[MODEL]).read_bytes())
    data["cloud"]["oauth"][CHATGPT] = workspace._plan(store, "ad" * 32)
    path.write_text(json.dumps(data))
    yield tmp_path
    assert not provider.calls


def _reply(ws, request):
    for _ in range(32):
        row = json.loads(ws.recv(timeout=5))
        if row["type"] in ("automation:error", "automation:accepted") and row["request_id"] == request:
            return row
    pytest.fail("missing automation decision")


def _choose(ws, sid, provider, model, request, binding=None):
    choice = {"type": "mode:set", "id": sid, "scope": "session", "mode": "cloud",
              "provider": provider, "model": model, "request_id": request}
    if binding is not None:
        choice["expected_account_binding"] = binding
    ws.send(json.dumps(choice))
    assert frame(ws, "session:settings:ack", session_id=sid, request_id=request)["status"] == "applied"


def _select_plan(ws, sid):
    rows = {row["id"]: row for row in options(ws, sid)["providers"]}
    assert {workspace.WORKSPACE, google.PROVIDER, MINIMAX_OAUTH}.isdisjoint(rows)
    plan = rows[CHATGPT]
    model = plan["models"][0]["id"]
    _choose(ws, sid, CHATGPT, model, "scoped", plan["account_binding"])
    return {"mode": "cloud", "provider": CHATGPT, "model": model}


@pytest.mark.parametrize("action", ["add", "update"])
def test_automation_cannot_borrow_a_reviewed_chat_account(plan_profile, action):
    with running(plan_profile, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        if action == "update":
            _choose(ws, sid, "custom-fixture", "test-A", "ordinary")
            original = create(ws)
        route = _select_plan(ws, sid)
        request = {"type": "automation:" + action, "request_id": "not-delegable"}
        if action == "add":
            request.update(name="Scope check", prompt="Inert fixture", trigger={"type": "webhook"},
                           create_request_id="no-schedule")
        else:
            request.update(id=original["id"], model_route=route)
        ws.send(json.dumps(request))
        reply = _reply(ws, "not-delegable")
        assert reply["type"] == "automation:error"
        assert reply["error"] == "automation_model_route_unavailable"
        assert options(ws, sid)["current"]["provider"] == CHATGPT
        ws.send(json.dumps({"type": "automation:list", "request_id": "items"}))
        items = frame(ws, "automations")["items"]
        if action == "add":
            assert items == []
        else:
            [saved] = items
            assert saved["id"] == original["id"]
            assert saved["model_route"] == original["model_route"]


@pytest.mark.parametrize("retired", [
    pytest.param(None, id=CHATGPT),
    pytest.param((workspace.WORKSPACE, workspace.MODEL), id=workspace.WORKSPACE),
    pytest.param((google.PROVIDER, google.NAME), id=google.PROVIDER),
    pytest.param((MINIMAX_OAUTH, "MiniMax-M2.5"), id=MINIMAX_OAUTH),
])
def test_saved_restricted_route_stays_visible_but_cannot_be_dispatched(plan_profile, retired):
    with running(plan_profile, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        _choose(ws, sid, "custom-fixture", "test-A", "valid")
        original = create(ws)
        route = _select_plan(ws, sid)
        if retired:
            route.update(provider=retired[0], model=retired[1])
            ws.send(json.dumps({"type": "automation:update", "id": original["id"],
                                "request_id": "retired", "model_route": route}))
            assert _reply(ws, "retired")["error"] == "automation_model_route_unavailable"
    # Reopen a previously saved definition even though a new write is blocked.
    path = plan_profile / "config/automations.json"
    contents = json.loads(path.read_bytes())
    [task] = contents["tasks"]
    task["model_route"] = route
    path.write_text(json.dumps(contents))
    baseline = path.read_bytes()
    jobs = _jobs(plan_profile)
    with running(plan_profile, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert options(ws, sid)["current"]["provider"] == CHATGPT
        ws.send(json.dumps({"type": "automation:list", "request_id": "view"}))
        [saved] = frame(ws, "automations")["items"]
        assert saved["id"] == original["id"]
        assert saved["model_route"] == task["model_route"]
        ws.send(json.dumps({"type": "automation:run", "id": saved["id"], "request_id": "manual"}))
        reply = _reply(ws, "manual")
        assert reply["type"] == "automation:error"
        assert reply["error"] == "automation_model_route_unavailable"
        hook = "/hook/" + original["webhook_token"]
        assert host.call("POST", hook, headers={"Idempotency-Key": "blocked"}, content=b"fixture").status_code == 503
        assert path.read_bytes() == baseline
        assert _jobs(plan_profile) == jobs
        ws.send(json.dumps({"type": "automation:update", "id": saved["id"], "request_id": "repair",
                            "model_route": original["model_route"]}))
        assert _reply(ws, "repair")["type"] == "automation:accepted"
        [repaired] = frame(ws, "automations")["items"]
        assert repaired["model_route"] == original["model_route"]
        assert options(ws, sid)["current"]["provider"] == CHATGPT
        assert _jobs(plan_profile) == jobs
