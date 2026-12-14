"""Exercise native extension controls with private profiles, offline packages and real workers."""

from __future__ import annotations

import asyncio
import json
import shutil
import time

import pytest

from artifacts.store import ContentAddressedArtifactStore
from extensions.packages_v2 import create_extension_package_service
from tests.test_extension_worker_host import _executable_package
from tests.test_rust_host import BINARY, frame, native_session, running
from work_fabric.models import WorkConflict
from work_fabric.service import WorkService


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PACKAGE = "local.skill-demo"
EXECUTABLE = "com.example.executable"
JOB = "extension.package.v2"
NATIVE_JOB = "extension.package.native.v2"


def skill(source, version="1.0.0"):
    (source / "skills/demo").mkdir(parents=True)
    (source / "variant1.plugin.json").write_text(json.dumps({
        "schema_version": 2, "id": PACKAGE, "name": "Demo plugin", "version": version,
        "contributes": {"skills": [{"id": "demo", "path": "skills/demo/SKILL.md"}]},
    }), encoding="utf-8")
    (source / "skills/demo/SKILL.md").write_text(
        "---\nname: Demo skill\ndescription: Offline fixture\n---\nRead Ω " + version,
        encoding="utf-8",
    )
    (source / "skills/demo/opaque.bin").write_bytes(b"\xff\0")
    return str(source)


def command(ws, operation, /, request="", *, reject=False, **payload):
    kind = "extension-v2:" + operation
    if operation.startswith("mcp."):
        kind = "mcp-v2:" + operation.split(".", 1)[1]
    ws.send(json.dumps({"type": kind, "request_id": request, **payload}))
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        reply = json.loads(ws.recv(timeout=max(.1, deadline - time.monotonic())))
        if reply["type"].startswith("extension-v2:") or reply["type"] == "error":
            break
    else:
        pytest.fail(f"missing extension reply for {operation}")
    assert reply["type"] == ("extension-v2:rejected" if reject else "extension-v2:accepted"), reply
    assert reply["schema"] == "variant1.extension-command.v2"
    assert reply["request_id"] == request.strip()[:512] and reply["operation"] == operation
    assert reply.get("chat_id") == (payload.get("chat_id") or None)
    if reject:
        assert reply["error"] and reply["reason_code"] and "result" not in reply
        return reply
    return reply["result"]


def jobs(ws):
    ws.send(json.dumps({"type": "work:jobs", "request_id": "jobs", "kind": JOB}))
    return frame(ws, "work:jobs", request_id="jobs")["jobs"]


def wait_job(ws, job_id, status="succeeded"):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        current = next(j for j in jobs(ws) if j["job_id"] == job_id)
        if current["status"] in {"succeeded", "failed", "unknown_effect", "cancelled"}:
            assert current["status"] == status, current
            return current
        time.sleep(.03)
    pytest.fail("extension package task did not settle")


def install(ws, chat, request, **options):
    receipt = command(ws, "package", request, chat_id=chat, **options)
    assert receipt["scope"]["chat_id"] == chat and receipt["kind"] == JOB
    assert receipt["max_attempts"] == 1 and receipt["idempotency_key"] == request
    assert receipt["owner"] == {"kind": "extension", "id": options.get("package_id", chat)}
    assert receipt["input_manifest"]["schema"] == "variant1.extension-package-request.v2"
    job = wait_job(ws, receipt["job_id"])
    assert job["attempt"] == 1 and job["result_ref"] and job["progress"]["phase"] == "complete"
    return job


def test_native_extension_catalog_controls_match_python_and_isolate_detached_windows(tmp_path):
    source = skill(tmp_path / "config/plugins/demo")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            assert command(ws, "list", "  inventory  ") == []
            assert command(ws, "rescan", reject=True)["error"] == "request_id is required"
            assert command(ws, "rescan", "bad", chat_id="other", reject=True)["reason_code"] == "PermissionError"
            assert command(ws, "list", "x" * 600) == []
            scan = command(ws, "rescan", "scan", chat_id=chat)
            assert scan["scan"]["installed"] == 1
            assert command(ws, "list", query="demo", limit=1) == scan["plugins"]
            assert command(ws, "list", query="unknown") == []
            status = command(ws, "status")
            assert status["installed"] == scan["plugins"] and status["workers"]["started"]
            detail = command(ws, "get", package_id=PACKAGE)
            resources = [command(ws, "resource", package_id=PACKAGE, contribution_id="demo", resource=name)
                         for name in ("SKILL.md", "opaque.bin")]
            assert resources[0]["text"].endswith("Ω 1.0.0") and resources[1]["binary"]
            command(ws, "resource", package_id=PACKAGE, contribution_id="demo",
                    resource="../../variant1.plugin.json", reject=True)
            assert not command(ws, "set-enabled", "off", package_id=PACKAGE, enabled=False)["active"]
            assert command(ws, "rescan", "unchanged")["scan"]["unchanged"] == 1
            assert not command(ws, "list")[0]["active"]
            command(ws, "set-enabled", "illtyped", package_id=PACKAGE, enabled="false", reject=True)
            assert not command(ws, "list")[0]["active"]
            assert command(ws, "set-enabled", "on", package_id=PACKAGE)["active"]
            with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
                frame(detached, "hello", view_chat_id=chat)
                assert command(detached, "get", package_id=PACKAGE)["active"]
                for action in ("rescan", "set-enabled", "package", "pin", "dev-mount", "invoke", "cancel"):
                    denial = command(detached, action, action, reject=True, package_id=PACKAGE, enabled=False,
                                     source=source, action="install", path=source)
                    assert denial["reason_code"] == "PermissionError"
            assert not jobs(ws) and command(ws, "list")[0]["active"]
            for op in ("mcp.catalog", "mcp.server", "mcp.invoke"):
                assert command(ws, op, "missing-owner", reject=True)["reason_code"] == "PermissionError"
            assert command(ws, "unknown", "unsupported", reject=True)["reason_code"] == "unsupported_operation"
        host.shutdown()
    python = create_extension_package_service(str(tmp_path / "data"))
    expected = python.inspect(PACKAGE)
    expected["contributions"] = python.list_contributions(PACKAGE, chat_id=chat)
    # Enabling the package again may advance its catalog pointer.
    assert {**detail, "catalog_revision": expected["catalog_revision"]} == expected
    assert resources == [python.read_resource(PACKAGE, "demo", name, chat_id=chat)
                         for name in ("SKILL.md", "opaque.bin")]


def test_native_package_jobs_pin_update_rollback_and_reboot(tmp_path):
    source = skill(tmp_path / "first")
    second = skill(tmp_path / "second", "2.0.0")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            for invalid in ({"action": "install", "package_id": "wrong", "source": source},
                            {"action": "install", "source": source, "package_digest": "wrong"},
                            {"action": "install", "source": "relative"},
                            {"action": "other"}):
                command(ws, "package", "reject", reject=True, **invalid)
            assert jobs(ws) == []
            first = install(ws, chat, "first", source=source, action="install")
            first_digest = first["input_manifest"]["source_identity"]["package_digest"]
            assert command(ws, "pin", "pin", package_id=PACKAGE)["package_digest"] == first_digest
            update = install(ws, chat, "next", source=second, action="update", package_id=PACKAGE)
            assert command(ws, "get", package_id=PACKAGE)["version"] == "2.0.0"
            assert command(ws, "resource", package_id=PACKAGE, contribution_id="demo",
                           resource="SKILL.md")["package_digest"] == first_digest
            command(ws, "package", "next", source=source, action="update", package_id=PACKAGE, reject=True)
            install(ws, chat, "undo", action="rollback", package_id=PACKAGE, version="1.0.0")
            assert command(ws, "get", package_id=PACKAGE)["package_digest"] == first_digest
            ws.send('{"type":"work:get","request_id":"snapshot"}')
            view = frame(ws, "work:snapshot", request_id="snapshot")
            assert JOB in view["runtime"]["scheduler"]["registered_kinds"]
            assert view["jobs"] and view["events"] and NATIVE_JOB not in json.dumps(view)
            assert all(job["kind"] == JOB for job in view["jobs"])
        host.shutdown()
    service = WorkService.open(data_dir=str(tmp_path / "data"))
    assert service.jobs.require(update["job_id"]).kind == NATIVE_JOB
    artifacts = ContentAddressedArtifactStore(str(tmp_path / "data/astb/artifacts"))
    receipt = json.loads(artifacts.read_bytes_scoped(update["result_ref"], chat))
    assert receipt["schema"] == "variant1.extension-package-result.v2" and receipt["action"] == "update"
    assert receipt["result"]["version"] == "2.0.0"
    shutil.rmtree(second)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            assert install(ws, chat, "next", source=second, action="update", package_id=PACKAGE) == update
            assert len(jobs(ws)) == 3 and command(ws, "get", package_id=PACKAGE)["version"] == "1.0.0"
        host.shutdown()


def test_lost_native_rollback_receipt_cannot_queue_a_second_change_in_python(tmp_path):
    first = skill(tmp_path / "one")
    second = skill(tmp_path / "two", "2.0.0")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            install(ws, chat, "install", action="install", source=first)
            install(ws, chat, "update", action="update", package_id=PACKAGE, source=second)
            receipt = install(ws, chat, "rollback", action="rollback", package_id=PACKAGE)
        host.shutdown()
    work = WorkService.open(data_dir=str(tmp_path / "data"))
    original = work.jobs.require(receipt["job_id"])
    assert original.status == "succeeded" and original.kind == NATIVE_JOB
    with pytest.raises(WorkConflict, match="already recorded"):
        work.jobs.create(
            JOB, owner_kind="extension", owner_id=PACKAGE, scope={"chat_id": chat},
            input_manifest={
                "schema": "variant1.extension-package-request.v2", "action": "rollback",
                "package_id": PACKAGE, "version": "", "activate": True, "source": "", "chat_id": chat,
            },
            idempotency_key="rollback",
        )
    assert work.jobs.require(original.job_id) == original and len(work.jobs.list()) == 3
    packages = create_extension_package_service(str(tmp_path / "data"))
    assert packages.inspect(PACKAGE)["version"] == "1.0.0"


def test_native_dev_mount_scope_snapshot_and_promotion(tmp_path):
    source = tmp_path / "dev"
    skill(source)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            mounted = command(ws, "dev-mount", "mount", path=str(source))
            assert mounted["chat_id"] == chat and mounted["chat_local"]
            resource = {"package_id": PACKAGE, "contribution_id": "demo", "resource": "SKILL.md"}
            assert command(ws, "resource", **resource)["package_digest"] == "dev:" + mounted["source_digest"]
            with host.ws() as other:
                native_session(other)
                other.send('{"type":"chat:session:new","request_id":"next"}')
                assert frame(other, "chat:session")["navigation"]["effective_id"] != chat
                command(other, "resource", reject=True, **resource)
                command(other, "package", "theirs", reject=True, action="promote_dev_mount", package_id=PACKAGE)
                assert not jobs(other)
            path = source / "skills/demo/SKILL.md"
            saved = path.read_bytes()
            path.write_bytes(saved + b"unconfirmed")
            command(ws, "package", "changed", reject=True, action="promote_dev_mount", package_id=PACKAGE)
            assert not jobs(ws)
            path.write_bytes(saved)
            args = {"action": "promote_dev_mount", "package_id": PACKAGE}
            receipt = install(ws, chat, "promote", **args)
            assert receipt["input_manifest"]["source_digest"] == mounted["source_digest"]
            assert command(ws, "resource", **resource)["package_digest"] == mounted["source_digest"]
            assert install(ws, chat, "promote", **args) == receipt
            assert len(jobs(ws)) == 1
        host.shutdown()


def test_native_extension_rechecks_queued_source_and_scope_at_restart(tmp_path):
    root = tmp_path / "package"
    source = skill(root)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            mount = command(ws, "dev-mount", "prepare", path=source)
        host.shutdown()
    service = WorkService.open(data_dir=str(tmp_path / "data"))
    manifest = {
        "schema": "variant1.extension-package-request.v2", "action": "install", "surface": "websocket",
        "package_id": PACKAGE, "version": "", "activate": True, "source": source, "chat_id": chat,
        "source_identity": {"package_id": PACKAGE, "version": "1.0.0", "package_digest": mount["source_digest"]},
    }
    def admit(key, **changes):
        record = service.jobs.create(
            NATIVE_JOB, owner_kind="extension", owner_id=PACKAGE, scope={"chat_id": chat}, max_attempts=1,
            input_manifest={**manifest, **changes}, idempotency_key=key,
        )
        return record.job_id

    changed = admit("changed")
    wrong_owner = admit("wrong-scope", chat_id="other")
    service.scheduler.register(JOB, lambda _: pytest.fail("Python claimed a native package job"))
    assert asyncio.run(service.scheduler.run_once()) == 0
    legacy = service.jobs.create(
        JOB, owner_kind="extension", owner_id=PACKAGE, scope={"chat_id": chat},
        input_manifest={k: v for k, v in manifest.items() if k not in {"surface", "source_identity"}},
        idempotency_key="legacy",
    )
    (root / "skills/demo/SKILL.md").write_text("replacement", encoding="utf-8")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            assert wait_job(ws, changed, "failed")["attempt"] == 1
            assert wait_job(ws, wrong_owner, "failed")["attempt"] == 1
            untouched = next(job for job in jobs(ws) if job["job_id"] == legacy.job_id)
            assert untouched["status"] == "queued" and untouched["attempt"] == 0
            command(ws, "package", "legacy", source=source, action="install", package_id=PACKAGE, reject=True)
            assert len(jobs(ws)) == 3
            assert command(ws, "list") == []
        host.shutdown()


def test_native_work_cancel_checks_trusted_scope_and_returns_public_kind(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
        host.shutdown()
    service = WorkService.open(data_dir=str(tmp_path / "data"))
    for key, scope in (
        ("global", {}), ("other", {"chat_id": "elsewhere"}),
        ("narrow", {"chat_id": chat, "workspace_id": "narrower-scope"}), ("mine", {"chat_id": chat}),
    ):
        service.jobs.create(NATIVE_JOB, job_id=key, scope=scope, owner_kind="extension",
                            owner_id=PACKAGE, idempotency_key=key, available_at=time.time() + 3600)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            for key in ("global", "other", "narrow", "mine"):
                ws.send(json.dumps({"type": "work:job:cancel", "job_id": key, "request_id": key,
                                    "chat_id": chat if key != "mine" else "wrong"}))
                frame(ws, "work:rejected", request_id=key, error="job_outside_active_chat")
            ws.send(json.dumps({"type": "work:job:cancel", "job_id": "mine", "request_id": "ok",
                                "expected_version": 1, "chat_id": chat}))
            receipt = frame(ws, "work:accepted", request_id="ok", operation="job.cancel")
            assert receipt["job"]["kind"] == JOB and receipt["job"]["status"] == "cancelled"
        host.shutdown()
    assert service.jobs.require("mine").kind == NATIVE_JOB
    assert all(service.jobs.require(key).status == "queued" for key in ("global", "other", "narrow"))


def operation(ws, handle, expected):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        row = command(ws, "operation", operation_id=handle["operation_id"])
        if row["status"] == expected:
            return row
        assert row["status"] in {"prepared", "dispatched"}, row
        time.sleep(.025)
    pytest.fail(f"plugin operation did not reach {expected}")


def test_native_plugin_scoped_context_cancellation_and_durable_effect_receipt(tmp_path):
    marker = tmp_path / "marker"
    counter = tmp_path / "count"
    package = _executable_package(tmp_path / "plugin")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            installed = install(ws, chat, "install", action="install", source=str(package))
            digest = installed["input_manifest"]["source_identity"]["package_digest"]
            command(ws, "invoke", "stale", reject=True, package_id=EXECUTABLE,
                    package_digest="expired", contribution_id="demo.counted", arguments={"marker": str(counter)})
            command(ws, "invoke", "malformed", reject=True, package_id=EXECUTABLE,
                    deadline_ms=[], contribution_id="demo.counted", arguments={"marker": str(counter)})
            assert not counter.exists()
            counted = dict(package_id=EXECUTABLE, package_digest=digest, contribution_id="demo.counted",
                           arguments={"marker": str(counter)}, idempotency_key="count-once")
            first = command(ws, "invoke", "count", **counted, context={"chat_id": "spoof"},
                            work_scope={"chat_id": "spoof"})
            assert first["schema"] == "variant1.plugin-operation-handle.v1"
            assert first["accepted"] and first["request_id"] == "count"
            row = operation(ws, first, "succeeded")
            assert row["context"]["chat_id"] == row["context"]["work_scope"]["chat_id"] == chat
            assert row["context"]["surface"] == "websocket"
            assert row["result"] == {"count": 1}
            assert command(ws, "invoke", "again", **counted)["operation_id"] == first["operation_id"]
            wait = dict(package_id=EXECUTABLE, contribution_id="demo.wait",
                        arguments={"marker": str(marker)}, idempotency_key="wait-once")
            active = command(ws, "invoke", "wait", **wait)
            target = active["operation_id"]
            deadline = time.monotonic() + 5
            while not marker.exists() and time.monotonic() < deadline:
                time.sleep(.025)
            assert marker.read_text() == "started"
            assert command(ws, "invoke", "alias", **wait)["operation_id"] == target
            with host.ws() as other:
                native_session(other)
                other.send('{"type":"chat:session:new","request_id":"next"}')
                assert frame(other, "chat:session")["navigation"]["effective_id"] != chat
                rejection = command(other, "operation", reject=True, operation_id=target)
                assert "marker" not in json.dumps(rejection)
                assert not command(other, "cancel", "deny", operation_id=target)["cancelled"]
                assert not command(other, "cancel", "deny-alias", target_request_id="alias")["cancelled"]
                command(other, "invoke", "replay", reject=True, **counted)
            assert not command(ws, "cancel", "mismatch", target_request_id="alias",
                               operation_id=first["operation_id"])["cancelled"]
            assert command(ws, "operation", operation_id=target)["status"] == "dispatched"
            assert command(ws, "cancel", "stop", target_request_id="alias", operation_id=target)["cancelled"]
            assert operation(ws, active, "unknown_effect")["attempt_count"] == 1
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
            assert frame(ws, "chat:session")["session"]["id"] == chat
            assert command(ws, "invoke", "again", **counted)["operation_id"] == first["operation_id"]
            stranded = command(ws, "invoke", "resume", **wait)
            assert stranded["terminal"] and stranded["status"] == "unknown_effect"
            assert stranded["operation_id"] == target
            assert counter.read_text() == "1" and operation(ws, first, "succeeded")["attempt_count"] == 1
        host.shutdown()
