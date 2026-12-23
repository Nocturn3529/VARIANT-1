"""Owner-confirmed category changes after a Python scheduler has used a native profile."""

import json
import re
import sqlite3
from contextlib import closing
from types import SimpleNamespace

import pytest

from artifacts.store import ContentAddressedArtifactStore
from capability_broker import CapabilityBroker
from runtime_profiles import identity_for_profile
from session_catalog.catalog import COVERED_BROKER_HANDLER_NAMES
from session_catalog.mutation import MUTATION_HANDLER
from session_catalog.profiles import ACTION_SURFACE
from session_catalog.service import CatalogService
from session_catalog.worker_surface import prepare_worker_surface
from session_runtime import SessionRuntimeRegistry, SessionRuntimeRepository
from tests.test_rust_host import BINARY, automation_result, frame, native_session, provider, running
from tools import Tool, ToolRegistry

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def legacy_category(root, key, category):
    base = root / "data" / "astb"
    with closing(sqlite3.connect(base / "kernel-mounts.sqlite3")) as db:
        catalogs = [json.loads(row[0])["bindings"] for row in db.execute("SELECT source FROM catalog_layouts")]
    worker = min(catalogs, key=len)
    registry = ToolRegistry()
    for row in worker:
        item = row["binding"]
        methods = [dict(method, name=method["alias"]) for method in row["methods"]]
        registry.register(Tool(item["alias"], "Local fixture", lambda: None, params=item["params"],
                               handler_revision="worker.v1", schema_revision=item["schema_revision"],
                               effect_class=item["effect_class"], object_methods=methods))
    repo = SessionRuntimeRepository(str(base / "astb.sqlite3"))
    store = ContentAddressedArtifactStore(str(base / "artifacts"))
    host = SimpleNamespace(version="0.1.0")
    runtimes = SessionRuntimeRegistry(repo, identity_factory=lambda *_: identity_for_profile(host, catalog, ACTION_SURFACE))
    broker = CapabilityBroker(
        registry=registry, runtime_registry=runtimes, artifact_store=store,
        enabled_resolver=lambda: {"read_file", MUTATION_HANDLER, "remote_handle_dispatch", *COVERED_BROKER_HANDLER_NAMES},
    )
    catalog = CatalogService(database_path=str(base / "astb.sqlite3"), artifact_store=store,
                             registry=registry, broker=broker, runtime_registry=runtimes,
                             enabled_resolver=broker.enabled_resolver)
    host.require_runtime = lambda: SimpleNamespace(session_runtimes=runtimes, catalog=catalog)
    assignment = prepare_worker_surface(host, source="automation", key=key)
    assert assignment["runtime_id"] == "worker:automation:" + key
    catalog.select(assignment["runtime_id"], category)
    return repo.get_runtime(assignment["runtime_id"]).to_dict()


def request(ws, task, action, ticket, response="automation:accepted", **fields):
    ws.send(json.dumps({"type": f"automation:{action}", "id": task, "request_id": ticket, **fields}))
    return frame(ws, response, request_id=ticket)


def test_disabled_task_requires_live_review_after_a_python_selection_change(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = request(ws, "", "add", "create", create_request_id="task", name="Local",
                       prompt="No effects", trigger={"type": "interval", "seconds": 3600})["id"]
        host.shutdown()
    prior = legacy_category(tmp_path, task, "build")
    assert prior["mount_revision"] == 1
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        job = request(ws, task, "run", "manual")["job_id"]
        assert automation_result(ws, task, job)["status"] == "ok"
        request(ws, task, "update", "disable", enabled=False)
        host.shutdown()
    assert len(provider.calls) == 1
    guidance = provider.calls[0]["messages"][0]["content"].split("This automation worker", 1)[1]
    assert "Current category is build." in guidance and "tools.read_file" in guidance
    assert all(alias not in guidance for alias in ("children.", "ask_user", "session.report_outcome", "peers."))
    changed = legacy_category(tmp_path, task, "explore")
    assert changed["mount_revision"] == 2

    def preview(ws, ticket):
        result = request(ws, task, "worker:review", ticket, "automation:worker:reviewed")
        assert result["id"] == task and re.fullmatch("[0-9a-f]{48}", result["review_id"])
        assert result["expires_in_ms"] == 30000
        assert result["review"] == {
            "schema": "variant1.worker-review.v1", "runtime_id": f"worker:automation:{task}",
            "previous_category_id": "build", "previous_mount_revision": 1,
            "legacy_category_id": "explore", "legacy_mount_revision": 2,
            "selected_category_id": "explore", "mount_revision": 2, "source": "legacy",
        }
        assert "proof" not in result
        return result["review_id"]

    def confirm(ws, ticket, nonce, *, success=False, **extra):
        event = "automation:worker:confirmed" if success else "automation:error"
        reply = request(ws, task, "worker:confirm", ticket, event, review_id=nonce, confirmed=True, **extra)
        assert reply["id"] == task
        if success:
            assert reply["review_id"] == nonce
        else:
            assert reply["error"] == "worker_review_unavailable"

    with running(tmp_path, mode="native") as host, host.ws() as first, host.ws() as other:
        sid = native_session(first)
        native_session(other)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as pinned:
            frame(pinned, "hello")
            refusal = request(pinned, task, "worker:review", "pinned", "automation:error")
            assert refusal["error"] == "main_deck_required"
        row = request(first, task, "list", "initial", "automations")["items"][0]
        assert not row["enabled"] and row["runtime"]["worker_review_available"]
        proof = preview(first, "disabled")
        request(other, task, "update", "activate", enabled=True)
        confirm(first, "active", proof)
        request(first, task, "worker:review", "active-check", "automation:error")
        request(other, task, "update", "deactivate", enabled=False)
        proof = preview(first, "idle")
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work:
            with work:
                assert work.execute(
                    "UPDATE work_job SET status='paused' WHERE job_id=? AND status='succeeded'", (job,)
                ).rowcount == 1
            confirm(first, "paused", proof)
            request(first, task, "worker:review", "blocked", "automation:error")
            with work:
                work.execute("UPDATE work_job SET status='succeeded' WHERE job_id=?", (job,))
        proof = preview(first, "check")
        confirm(other, "elsewhere", proof)
        request(other, task, "update", "rename", name="Changed")
        confirm(first, "changed", proof)
        confirm(first, "consumed", proof)
        proof = preview(first, "invalid")
        confirm(first, "extended", proof, category="operate")
        confirm(first, "denied", proof)
        proof = preview(first, "again")
        first.close()
        confirm(other, "reconnect", proof)
        proof = preview(other, "accept")
        confirm(other, "commit", proof, success=True)
        confirm(other, "repeat", proof)
        request(other, task, "worker:review", "no-drift", "automation:error")
        host.shutdown()

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        row = request(ws, task, "list", "restored", "automations")["items"][0]
        assert not row["enabled"] and row["name"] == "Changed"
        assert row["runtime"]["assignment_state"] == "pinned"
        assert row["runtime"]["selected_category_id"] == "explore"
        assert not row["runtime"].get("worker_review_available")
        assert row["runtime"]["kernel"]["state"] == "absent"
        host.shutdown()
    assert len(provider.calls) == 1
    assert SessionRuntimeRepository(str(tmp_path / "data/astb/astb.sqlite3")).get_runtime(
        "worker:automation:" + task).to_dict() == changed
