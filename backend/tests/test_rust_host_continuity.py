"""Native kernel controls using disposable chats and the loopback host fixture."""

import json
import secrets
import time

import pytest

from tests.test_rust_host import (
    BINARY, finish, frame, inventory, native_session, provider, running, submit, worker_reply,
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def command(ws, chat, operation, *, rejects=None, **options):
    request = secrets.token_hex(8)
    ws.send(json.dumps({"type": "kernel:" + operation.replace(".", ":"), "request_id": request,
                        "chat_id": chat, **options}))
    deadline = time.monotonic() + 15
    while True:
        remaining = deadline - time.monotonic()
        assert remaining > 0, f"missing kernel reply for {operation}"
        row = json.loads(ws.recv(timeout=remaining))
        if row["type"] != "model:request_manifest":
            break
        assert row["schema"] == "variant1.model-request-manifest.v1"
        assert row["run"]["session_id"] and row["run"]["run_id"]
    assert row["type"] == ("kernel:rejected" if rejects else "kernel:accepted"), row
    assert row["schema"] == "variant1.kernel-command.v1"
    assert (row["operation"], row["request_id"], row["chat_id"]) == (operation, request, chat)
    if rejects:
        assert row["reason_code"] == rejects, row
        assert "result" not in row and row["error"]
        return row
    assert "error" not in row
    return row["result"]


def new_chat(ws):
    ws.send(json.dumps({"type": "chat:session:new", "request_id": secrets.token_hex(8)}))
    return frame(ws, "chat:session")["navigation"]["effective_id"]


def execute(ws, provider, chat, ticket, code):
    provider.tool = {"code": code}
    submit(ws, chat, ticket, ticket)
    finish(ws, chat, ticket)
    result = worker_reply(provider)
    assert result["status"] == "ok", result
    return result["text"].strip()


def test_native_policy_cas_invalid_inputs_and_detached_ownership(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        source = native_session(ws)
        initial = command(ws, source, "continuity.get")
        assert initial["runtime_chat_id"] == source
        assert initial["policy"]["override"] is None
        for bad in ("worker:automation:slot", "childchat_x", "chat:missing"):
            command(ws, bad, "continuity.get", rejects="invalid_chat_scope")
        command(ws, source, "continuity.get", session_id="other", rejects="invalid_chat_scope")
        command(ws, source, "capsule.create", rejects="invalid_generation")
        command(ws, source, "capsule.restore", capsule_ref="artifact://sha256/" + "1" * 64,
                rejects="invalid_generation")
        command(ws, source, "capsule.inspect", capsule_ref="/some/path", rejects="invalid_capsule_ref")
        command(ws, source, "checkpoint", generation=1, reason="x" * 257, rejects="invalid_reason")
        for params, code in [
            ({}, "continuity_policy_empty"),
            ({"restore_on_boot": 1}, "continuity_policy_invalid"),
            ({"checkpoint_enabled": False, "restore_on_boot": True}, "continuity_policy_conflict"),
            ({"checkpoint_enabled": True, "inherit_defaults": True}, "continuity_policy_conflict"),
            ({"checkpoint_enabled": True, "configured_by": {"kind": "system"}}, "invalid_kernel_command"),
        ]:
            command(ws, source, "continuity.set", rejects=code, **params)
        for generation in (True, -1, 0, 0.5, "1", None):
            command(ws, source, "capsule.create", generation=generation, rejects="invalid_generation")
        changed = command(ws, source, "continuity.set", restore_on_boot=True, expected_revision=0)
        policy = changed["policy"]
        assert policy["effective"]["checkpoint_enabled"] and policy["effective"]["restore_on_boot"]
        assert policy["override"]["configured_by"] == {"kind": "user", "id": "local"}
        assert policy["override"]["revision"] == 1
        command(ws, source, "continuity.set", expected_revision=0, inherit_defaults=True,
                rejects="continuity_policy_stale")
        assert command(ws, source, "continuity.get") == changed
        target = new_chat(ws)
        assert command(ws, target, "continuity.get")["policy"]["override"] is None
        with host.ws(f"&view_role=detached_chat&view_chat_id={source}") as detached:
            frame(detached, "hello")
            assert command(detached, source, "continuity.get") == changed
            detached.send(json.dumps({"type": "kernel:continuity:set", "request_id": "foreign",
                                      "chat_id": target, "checkpoint_enabled": True}))
            frame(detached, "error", error="detached_chat_owner_mismatch")
            command(detached, source, "capsule.fork", capsule_ref="artifact://sha256/" + "0" * 64,
                    target_chat_id=target, rejects="invalid_chat_scope")
        assert not inventory(ws)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert command(ws, source, "continuity.get") == changed
        cleared = command(ws, source, "continuity.set", expected_revision=1, inherit_defaults=True)
        assert cleared["policy"]["source"] == "global_default"
        assert cleared["policy"]["override"]["revision"] == 2
        assert not inventory(ws)


SEED = """
box = {'n': 7}
alias = box
written = open('single-effect', 'a', encoding='utf8').write('x')
print('ready')
"""
OBSERVE = "print(box['n'], alias is box, 'later' in globals())"


def test_native_checkpoint_restore_and_scoped_fork_keep_aliases_without_replaying(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        source = native_session(ws)
        assert execute(ws, provider, source, "seed", SEED) == "ready"
        first, = inventory(ws)
        generation = first["generation"]
        for method in ("checkpoint", "capsule.create"):
            command(ws, source, method, generation=generation + 1, rejects="kernel_generation_changed")
        state = command(ws, source, "continuity.get")
        assert state["latest_capsule"] is None and state["latest_checkpoint"] is None
        saved = command(ws, source, "checkpoint", generation=generation, reason="manual test")
        assert saved["status"] == "captured", saved
        assert saved["boundary"] == "manual test"
        assert command(ws, source, "continuity.get")["latest_checkpoint"]["capsule_ref"] == saved["capsule_ref"]
        manifest = command(ws, source, "capsule.create", generation=generation)
        ref = manifest["artifact_ref"]
        assert manifest["parent_capsule_ref"] == saved["capsule_ref"]
        inspected = command(ws, source, "capsule.inspect", capsule_ref=ref)
        assert inspected["verified"] and inspected["manifest"]["artifact_ref"] == ref
        assert "data_b64" not in json.dumps(inspected)
        target = new_chat(ws)
        command(ws, target, "capsule.inspect", capsule_ref=ref, rejects="capsule_scope_denied")
        command(ws, target, "capsule.restore", capsule_ref=ref, generation=0, rejects="capsule_scope_denied")
        command(ws, source, "capsule.restore", capsule_ref=ref, generation=generation + 1,
                rejects="kernel_generation_changed")
        command(ws, source, "capsule.restore", capsule_ref=ref, generation=generation,
                require_compatible=False, rejects="capsule_compatibility_required")
        command(ws, source, "capsule.fork", target_chat_id=source, capsule_ref=ref,
                rejects="capsule_fork_target_invalid")
        for bad in ("worker:automation:job", "childchat_worker", "missing"):
            command(ws, source, "capsule.fork", target_chat_id=bad, capsule_ref=ref,
                    rejects="invalid_chat_scope")
        command(ws, source, "capsule.fork", target_chat_id=target, capsule_ref="", rejects="invalid_capsule_ref")
        command(ws, source, "capsule.fork", target_chat_id=target, capsule_ref=ref,
                target_generation=True, rejects="invalid_generation")
        assert len(inventory(ws)) == 1
        assert execute(ws, provider, source, "change", "later=True; box['n']=9; print(box['n'])") == "9"
        restored = command(ws, source, "capsule.restore", capsule_ref=ref, generation=generation)
        assert restored["namespace_reinstalled"] and "later" in restored["removed_names"]
        assert restored["lineage"]["persisted"]
        assert execute(ws, provider, source, "observe", OBSERVE) == "7 True False"
        fork = command(ws, source, "capsule.fork", capsule_ref=ref, target_chat_id=target,
                       generation=generation, target_generation=0)
        assert not fork["created_capsule"] and fork["capsule_ref"] == ref
        assert fork["source_runtime_chat_id"] == source and fork["target_runtime_chat_id"] == target
        assert fork["restore"]["namespace_reinstalled"] and fork["restore"]["lineage"]["persisted"]
        assert command(ws, target, "capsule.inspect", capsule_ref=ref)["verified"]
        command(ws, source, "capsule.fork", target_chat_id=target, capsule_ref=ref,
                rejects="capsule_fork_target_occupied")
        assert execute(ws, provider, target, "fork", OBSERVE) == "7 True False"
        assert execute(ws, provider, target, "change-fork", "box['n']=17; print(alias['n'])") == "17"
        assert execute(ws, provider, source, "verify-source", OBSERVE) == "7 True False"
        assert (tmp_path / "single-effect").read_text() == "x"
        assert len(provider.calls) == 12


def release(ws, sid, generation):
    ws.send(json.dumps({"type": "kernel:release", "request_id": "release",
                        "chat_id": sid, "generation": generation}))
    frame(ws, "kernel:release:result", ok=True, chat_id=sid, request_id="release")


def test_native_busy_source_or_target_fences_even_between_cells(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        source = native_session(ws)
        assert native_session(other) == source
        target = new_chat(ws)
        assert execute(ws, provider, source, "init", SEED) == "ready"
        first, = inventory(ws)
        generation = first["generation"]
        manifest = command(ws, source, "capsule.create", generation=generation)
        ref = manifest["artifact_ref"]
        provider.tool = None
        submit(ws, target, "busy", "hold")
        try:
            assert provider.hold.wait(4)
            assert command(other, target, "continuity.get")["policy"]["override"] is None
            for op, options in [
                ("continuity.set", {"restore_on_boot": True}),
                ("checkpoint", {"generation": 1}),
                ("capsule.create", {"generation": 1}),
                ("capsule.restore", {"generation": 0, "capsule_ref": ref}),
                ("capsule.fork", {"target_chat_id": source, "capsule_ref": ref}),
            ]:
                command(other, target, op, rejects="kernel_busy", **options)
            command(other, source, "capsule.fork", target_chat_id=target, capsule_ref=ref, rejects="kernel_busy")
            assert command(other, source, "capsule.inspect", capsule_ref=ref)["verified"]
        finally:
            provider.release.set()
        finish(ws, target, "busy")
        command(other, source, "capsule.fork", target_chat_id=target, capsule_ref=ref,
                rejects="capsule_fork_target_occupied")
        assert command(other, target, "continuity.get")["policy"]["override"] is None
        assert len(inventory(other)) == 1


def test_native_cold_restore_and_fork_respect_durable_target_occupancy(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        source = native_session(ws)
        assert execute(ws, provider, source, "init", SEED) == "ready"
        first, = inventory(ws)
        generation = first["generation"]
        ref = command(ws, source, "capsule.create", generation=generation)["artifact_ref"]
        release(ws, source, generation)
        assert not inventory(ws)
        command(ws, source, "capsule.restore", capsule_ref=ref, generation=generation,
                rejects="kernel_generation_changed")
        assert command(ws, source, "capsule.inspect", capsule_ref=ref)["verified"]
        assert not inventory(ws)
        restored = command(ws, source, "capsule.restore", capsule_ref=ref, generation=0)
        assert restored["kernel_generation"] > generation
        assert execute(ws, provider, source, "after", OBSERVE) == "7 True False"
        target = new_chat(ws)
        fork = command(ws, source, "capsule.fork", capsule_ref=ref, target_chat_id=target)
        assert fork["restore"]["lineage"]["persisted"]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert not inventory(ws)
        command(ws, source, "capsule.fork", capsule_ref=ref, target_chat_id=target,
                rejects="capsule_fork_target_occupied")
        assert not inventory(ws)
        assert command(ws, target, "continuity.get")["latest_capsule"]["capsule_ref"] == ref
        assert (tmp_path / "single-effect").read_text() == "x"


def test_native_automatic_checkpoint_recovery_never_reruns_original_cell(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        command(ws, sid, "continuity.set", restore_on_boot=True, expected_revision=0)
        assert execute(ws, provider, sid, "init", SEED) == "ready"
        first, = inventory(ws)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        state = command(ws, sid, "continuity.get")
        saved = state["latest_checkpoint"]
        assert saved["status"] == "captured" and saved["boundary"] == "backend_shutdown"
        assert saved["kernel_generation"] == first["generation"]
        assert not inventory(ws)
        assert execute(ws, provider, sid, "next", OBSERVE) == "7 True False"
        restored = command(ws, sid, "continuity.get")["latest_auto_restore"]
        assert restored["status"] == "restored", restored
        assert restored["capsule_ref"] == saved["capsule_ref"]
        assert restored["kernel_generation"] > first["generation"]
        assert (tmp_path / "single-effect").read_text() == "x"
        assert len(provider.calls) == 4
