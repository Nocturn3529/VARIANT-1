"""Isolated Python recovery of automations saved by a native host."""

import asyncio
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

import server_http
import ws_automations
from automation.store import AutomationStore
from host_workflow_service import AUTOMATION_EXECUTION_JOB, WorkflowService
from tests.support.model_routes import RouteAwareRouter
from work_fabric.jobs import JobResult
from work_fabric.service import WorkService


ORDINARY = {"mode": "cloud", "provider": "sample", "model": "example"}
SCOPED = [
    {**ORDINARY, "provider": "opencode-go-workspace"},
    {**ORDINARY, "provider": "Google_Antigravity_Native"},
    {"mode": "local", "provider": "local", "model": "demo.gguf", "_local_attachment_v1": True},
    {**ORDINARY, "account_binding": "x"},
    {**ORDINARY, "expected_account_binding": None},
    {**ORDINARY, "account_id": "removed-account"},
    {**ORDINARY, "credential_id": "not-transferable"},
    "unknown-saved-route",
]
ERROR = "automation_model_route_unavailable"


def _saved(tmp_path, route):
    path = tmp_path / "automations.json"
    store = AutomationStore(str(path))
    hook = store.add("hook", "fixture", {"type": "webhook", "token": "local"}, model_route=ORDINARY)
    timer = store.add("timer", "fixture", {"type": "interval", "seconds": 60}, model_route=ORDINARY)
    doc = json.loads(path.read_bytes())
    for task in doc["tasks"]:
        task["model_route"] = route
    path.write_text(json.dumps(doc))
    return AutomationStore(str(path)), hook["id"], timer["id"], path


@pytest.mark.parametrize("route", SCOPED)
@pytest.mark.asyncio
async def test_saved_scope_prevents_new_claims_without_hiding_the_task(tmp_path, route):
    store, hook, timer, path = _saved(tmp_path, route)
    before = path.read_bytes()
    assert store.get(timer)["model_route"] == route
    assert store.claim_due_tasks(now_ts=4_102_444_800) == []
    workflows = SimpleNamespace(run_automation=AsyncMock())
    srv = SimpleNamespace(automations=store, require_runtime=lambda: SimpleNamespace(workflows=workflows))
    request = SimpleNamespace(headers={"idempotency-key": "inert"}, body=AsyncMock(return_value=b"test"),
                              client=SimpleNamespace(host="127.0.0.1"))
    assert (await server_http.handle_webhook(srv, "local", request)).status_code == 503
    workflows.run_automation.assert_not_called()
    assert path.read_bytes() == before
    assert store.update(timer, {"model_route": ORDINARY})
    [claim] = store.claim_due_tasks(now_ts=4_102_444_800)
    assert claim["task"]["id"] == timer
    assert store.get(hook)["model_route"] == route


@pytest.mark.parametrize("route", SCOPED)
@pytest.mark.asyncio
async def test_authentication_does_not_transfer_to_background_commands(tmp_path, route):
    store, hook, _, path = _saved(tmp_path, route)
    before = path.read_bytes()
    work = WorkService.open(str(tmp_path / "work.sqlite3"))
    router = RouteAwareRouter()
    workflows = WorkflowService(SimpleNamespace(automations=store, router=router))
    workflows.bind_work(work)
    runtime = SimpleNamespace(
        workflows=workflows, sessions=SimpleNamespace(get_model_route=lambda sid: route),
        session_runtimes=SimpleNamespace(snapshot=lambda _runtime_id: {}),
        kernel=SimpleNamespace(status=lambda _runtime_id: {}),
    )
    srv = SimpleNamespace(automations=store, router=router, require_runtime=lambda: runtime,
                          hub=SimpleNamespace(broadcast=AsyncMock()))
    handlers = {}

    def on(*names):
        def register(f):
            handlers.update(dict.fromkeys(names, f))
            return f
        return register

    ws_automations.register(on)
    session = SimpleNamespace(viewed_session_id="owner")
    for action, values in (
        ("add", {"name": "named", "prompt": "fixture", "trigger": {"type": "webhook"}}),
        ("update", {"id": hook, "model_route": route}),
        ("run", {"id": hook}),
    ):
        ws = SimpleNamespace(send_json=AsyncMock())
        msg = {"type": "automation:" + action, "request_id": action, **values}
        await handlers[msg["type"]](srv, ws, session, msg)
        reply = ws.send_json.await_args.args[0]
        assert (reply["type"], reply["action"], reply["request_id"]) == ("automation:error", action, action)
        assert reply["error"] == ERROR
    assert workflows.manual_automation_job(hook, "run") is None
    assert path.read_bytes() == before


@pytest.mark.parametrize("route", SCOPED)
@pytest.mark.asyncio
async def test_blocked_queued_snapshot_stays_unleased_while_other_work_runs(tmp_path, route):
    store, hook, _, _ = _saved(tmp_path, route)
    original = store.get(hook)
    assert store.update(hook, {"model_route": ORDINARY})
    work = WorkService.open(str(tmp_path / "work.sqlite3"))
    workflows = WorkflowService(SimpleNamespace(automations=store, router=RouteAwareRouter()))
    workflows.bind_work(work)
    blocked = work.jobs.create(AUTOMATION_EXECUTION_JOB, owner_kind="automation", owner_id=hook,
                               priority=500, input_manifest={"task": original, "trigger_source": "manual"})
    done = asyncio.Event()

    async def execute(_ctx):
        done.set()
        return JobResult()

    work.register_job_handler("unrelated.name", execute)
    other = work.jobs.create("unrelated.name", owner_kind="test", owner_id="ordinary")
    try:
        assert await work.scheduler.run_once() == 1
        await asyncio.wait_for(done.wait(), 3)
        assert (await work.jobs.wait(other.job_id, timeout_s=3)).status == "succeeded"
        assert work.jobs.get(blocked.job_id) == blocked
        assert await work.scheduler.run_once() == 0
    finally:
        await work.scheduler.shutdown()


def test_scheduled_and_webhook_claims_use_their_own_authority_on_reopen(tmp_path):
    path = tmp_path / "automations.json"
    store = AutomationStore(str(path))
    hook = store.add("hook", "fixture", {"type": "webhook", "token": "local"}, model_route=ORDINARY)
    timer = store.add("timer", "fixture", {"type": "interval", "seconds": 60}, model_route=ORDINARY)
    store.admit_trigger(hook["id"], claim_id="saved")
    store.claim_due_tasks(now_ts=4_102_444_800)
    data = json.loads(path.read_bytes())
    for task in data["tasks"]:
        claim = task.get("scheduled_claim") or task["trigger_claims"][0]
        claim["task_snapshot"]["model_route"] = SCOPED[0]
    path.write_text(json.dumps(data))
    store = AutomationStore(str(path))
    before = path.read_bytes()
    assert store.recover_trigger_claims() == []
    assert store.recover_scheduled_claims() == []
    with pytest.raises(ValueError, match=ERROR):
        store.admit_trigger(hook["id"], claim_id="saved")
    assert path.read_bytes() == before
    assert store.get(timer["id"])["scheduled_claim"]["task_snapshot"]["model_route"] == SCOPED[0]
    assert store.get(hook["id"])["trigger_claims"][0]["task_snapshot"]["model_route"] == SCOPED[0]
    assert store.update(timer["id"], {"enabled": False})
    assert store.update(hook["id"], {"enabled": False})
    assert "scheduled_claim" not in store.get(timer["id"])
    assert not store.get(hook["id"]).get("trigger_claims")
