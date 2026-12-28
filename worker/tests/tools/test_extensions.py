"""Exercise native extension controls with private profiles, offline packages and real workers."""

from __future__ import annotations

import json
import shutil
import time

from pathlib import Path

import pytest

from tests.artifact_fixture import ContentAddressedArtifactStore
from tests.plugin_fixture import _executable_package
from tests.host.test_host import BINARY, frame, native_session, running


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


def reviewed(ws, chat, op, request, **options):
    snapshot = command(ws, op, request, chat_id=chat, preview=True, **options)
    if "receipt" in snapshot:
        assert op == "package" and "review_id" not in snapshot
        return snapshot["receipt"]
    assert snapshot["schema"] == "variant1.extension-change.v1"
    item = snapshot["item"]
    assert item["chat_id"] == chat and item["operation"] == op
    return command(ws, op, request + "-approve", chat_id=chat, approved=True,
                   review_id=snapshot["review_id"], item=item)


def install(ws, chat, request, **options):
    receipt = reviewed(ws, chat, "package", request, **options)
    assert receipt["scope"]["chat_id"] == chat and receipt["kind"] == JOB
    assert receipt["max_attempts"] == 1 and receipt["idempotency_key"] == request
    assert receipt["owner"] == {"kind": "extension", "id": options.get("package_id", chat)}
    assert receipt["input_manifest"]["schema"] == "variant1.extension-package-request.v2"
    job = wait_job(ws, receipt["job_id"])
    assert job["attempt"] == 1 and job["result_ref"] and job["progress"]["phase"] == "complete"
    return job


def install_fixture(profile, source, *, activate=True):
    source = Path(source)
    with running(profile, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            receipt = install(ws, chat, "install-" + source.name, action="install",
                              source=str(source), activate=activate)
        host.shutdown()
        return receipt


def test_native_extension_catalog_controls_isolate_detached_windows(tmp_path):
    source = skill(tmp_path / "config/plugins/demo")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            assert command(ws, "list", "  inventory  ") == []
            assert command(ws, "rescan", reject=True)["error"] == "request_id is required"
            assert command(ws, "rescan", "bad", chat_id="other", reject=True)["reason_code"] == "PermissionError"
            assert command(ws, "list", "x" * 600) == []
            scan = reviewed(ws, chat, "rescan", "scan")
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
            assert not reviewed(ws, chat, "set-enabled", "off", package_id=PACKAGE, enabled=False)["active"]
            assert reviewed(ws, chat, "rescan", "unchanged")["scan"]["unchanged"] == 1
            assert not command(ws, "list")[0]["active"]
            command(ws, "set-enabled", "illtyped", chat_id=chat, preview=True, package_id=PACKAGE, enabled="false", reject=True)
            assert not command(ws, "list")[0]["active"]
            assert reviewed(ws, chat, "set-enabled", "on", package_id=PACKAGE, enabled=True)["active"]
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
                command(ws, "package", "reject", chat_id=chat, preview=True, reject=True, **invalid)
            assert jobs(ws) == []
            first = install(ws, chat, "first", source=source, action="install")
            first_digest = first["input_manifest"]["source_identity"]["package_digest"]
            assert reviewed(ws, chat, "pin", "pin", package_id=PACKAGE)["package_digest"] == first_digest
            update = install(ws, chat, "next", source=second, action="update", package_id=PACKAGE)
            assert command(ws, "get", package_id=PACKAGE)["version"] == "2.0.0"
            assert command(ws, "resource", package_id=PACKAGE, contribution_id="demo",
                           resource="SKILL.md")["package_digest"] == first_digest
            command(ws, "package", "next", chat_id=chat, preview=True, source=source, action="update", package_id=PACKAGE, reject=True)
            install(ws, chat, "undo", action="rollback", package_id=PACKAGE, version="1.0.0")
            assert command(ws, "get", package_id=PACKAGE)["package_digest"] == first_digest
            ws.send('{"type":"work:get","request_id":"snapshot"}')
            view = frame(ws, "work:snapshot", request_id="snapshot")
            assert JOB in view["runtime"]["scheduler"]["registered_kinds"]
            assert view["jobs"] and view["events"] and NATIVE_JOB not in json.dumps(view)
            assert all(job["kind"] == JOB for job in view["jobs"])
        host.shutdown()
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


def test_native_dev_mount_scope_snapshot_and_promotion(tmp_path):
    source = tmp_path / "dev"
    skill(source)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            mounted = reviewed(ws, chat, "dev-mount", "mount", path=str(source))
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
            command(ws, "package", "changed", chat_id=chat, preview=True, reject=True, action="promote_dev_mount", package_id=PACKAGE)
            assert not jobs(ws)
            path.write_bytes(saved)
            args = {"action": "promote_dev_mount", "package_id": PACKAGE}
            receipt = install(ws, chat, "promote", **args)
            assert receipt["input_manifest"]["source_digest"] == mounted["source_digest"]
            assert command(ws, "resource", **resource)["package_digest"] == mounted["source_digest"]
            assert install(ws, chat, "promote", **args) == receipt
            assert len(jobs(ws)) == 1
        host.shutdown()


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


def test_operator_changes_require_the_original_workspace_owner_and_exact_decision(tmp_path):
    from tests.tools.test_project_rebind import choose

    source = skill(tmp_path / "fixture")
    content = tmp_path / "fixture/skills/demo/SKILL.md"
    options = {"action": "install", "source": source, "package_id": PACKAGE}
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        assert native_session(other) == chat

        def preview(key):
            return command(ws, "package", key, chat_id=chat, preview=True, **options)

        def refuse(proof, *, item=None, owner=ws):
            command(owner, "package", "confirm", chat_id=chat, reject=True,
                    review_id=proof["review_id"], item=item or proof["item"], approved=True)
            assert not jobs(ws) and not command(ws, "list")

        for op, params in (("package", options), ("dev-mount", {"path": source}),
                           ("rescan", {}), ("pin", {"package_id": PACKAGE}),
                           ("set-enabled", {"enabled": True, "package_id": PACKAGE})):
            command(ws, op, "bare", chat_id=chat, reject=True, **params)
        for name, value in (("package_id", "other.demo"), ("version", "2.0.0"), ("package_digest", "0" * 64)):
            proof = preview("review-" + name)
            item = proof["item"]
            assert item["identity"]["version"] == "1.0.0"
            refuse(proof, item={**item, "identity": {**item["identity"], name: value}})
            refuse(proof)
        proof = preview("window")
        refuse(proof, owner=other)
        assert choose(other, chat, tmp_path)["ok"]
        refuse(proof)
        proof = preview("changed")
        content.write_bytes(content.read_bytes() + b" different")
        refuse(proof)
        proof = preview("decline")
        answer = command(ws, "package", "no", chat_id=chat, approved=False,
                         item=proof["item"], review_id=proof["review_id"])
        assert not answer["changed"]
        refuse(proof)
        assert not (tmp_path / "data/extensions/packages").exists()


def test_dev_mount_update_and_rollback_recheck_the_selected_revision_before_enqueue(tmp_path):
    first = skill(tmp_path / "first")
    next_version = skill(tmp_path / "next", "2.0.0")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)

        def reject_changed(op, key, target, **options):
            before = jobs(ws)
            view = command(ws, op, key, chat_id=chat, preview=True, **options)
            contents = target.read_bytes()
            try:
                target.write_bytes(contents + b"changed")
                command(ws, op, "confirm-" + key, chat_id=chat, reject=True, approved=True,
                        item=view["item"], review_id=view["review_id"])
            finally:
                target.write_bytes(contents)
            assert jobs(ws) == before

        reject_changed("dev-mount", "dev", Path(first) / "skills/demo/opaque.bin", path=first)
        old = install(ws, chat, "initial", source=first, action="install")
        digest = old["input_manifest"]["source_identity"]["package_digest"]
        reject_changed("package", "update", Path(next_version) / "skills/demo/opaque.bin",
                       source=next_version, action="update", package_id=PACKAGE)
        install(ws, chat, "actual-update", source=next_version, action="update", package_id=PACKAGE)
        previous = tmp_path / "data/extensions/packages" / digest / "source/skills/demo/opaque.bin"
        reject_changed("package", "rollback", previous, action="rollback", package_id=PACKAGE)
        assert command(ws, "get", package_id=PACKAGE)["version"] == "2.0.0"
        assert len(jobs(ws)) == 2
