"""Chat-only model accounts may not authorize background work."""

import json
import os

import pytest

from tests import test_rust_host_google as google
from tests import test_rust_host_workspace as workspace
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import options, selected
from tests.test_rust_host_profile_trial import _jobs
from tests.test_rust_host_subscription import GLOBAL
from tests.test_rust_host_webhooks import create


pytestmark = pytest.mark.skipif(not BINARY or os.name == "nt", reason="requires source host and Fernet")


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


@pytest.mark.parametrize("provider", [workspace.WORKSPACE, google.PROVIDER])
@pytest.mark.parametrize("action", ["add", "update"])
def test_automation_cannot_borrow_a_reviewed_chat_account(tmp_path, selected, provider, action):
    if provider == google.PROVIDER:
        google._account(tmp_path, selected)
    else:
        workspace._setup(tmp_path, selected)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        rows = {row["id"]: row for row in options(ws, sid)["providers"]}
        if action == "update":
            _choose(ws, sid, GLOBAL, rows[GLOBAL]["models"][0]["id"], "ordinary")
            original = create(ws)
        group = rows[provider]
        model = group["models"][0]["id"]
        _choose(ws, sid, provider, model, "scoped", group["account_binding"])
        route = {"mode": "cloud", "provider": provider, "model": model}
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
        assert options(ws, sid)["current"]["provider"] == provider
        ws.send(json.dumps({"type": "automation:list", "request_id": "items"}))
        items = frame(ws, "automations")["items"]
        if action == "add":
            assert items == []
        else:
            [saved] = items
            assert saved["id"] == original["id"]
            assert saved["model_route"] == original["model_route"]


@pytest.mark.parametrize("provider", [workspace.WORKSPACE, google.PROVIDER])
def test_saved_chat_only_route_stays_visible_but_cannot_be_dispatched(tmp_path, selected, provider):
    if provider == google.PROVIDER:
        google._account(tmp_path, selected)
    else:
        workspace._setup(tmp_path, selected)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        rows = {row["id"]: row for row in options(ws, sid)["providers"]}
        _choose(ws, sid, GLOBAL, rows[GLOBAL]["models"][0]["id"], "valid")
        original = create(ws)
        _choose(ws, sid, provider, rows[provider]["models"][0]["id"], "scoped", rows[provider]["account_binding"])
    path = tmp_path / "config/automations.json"
    contents = json.loads(path.read_bytes())
    [task] = contents["tasks"]
    task["model_route"] = {"mode": "cloud", "provider": provider, "model": rows[provider]["models"][0]["id"]}
    path.write_text(json.dumps(contents))
    baseline = path.read_bytes()
    jobs = _jobs(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert options(ws, sid)["current"]["provider"] == provider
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
        assert _jobs(tmp_path) == jobs
        ws.send(json.dumps({"type": "automation:update", "id": saved["id"], "request_id": "repair",
                            "model_route": original["model_route"]}))
        assert _reply(ws, "repair")["type"] == "automation:accepted"
        [repaired] = frame(ws, "automations")["items"]
        assert repaired["model_route"] == original["model_route"]
        assert options(ws, sid)["current"]["provider"] == provider
        assert _jobs(tmp_path) == jobs
