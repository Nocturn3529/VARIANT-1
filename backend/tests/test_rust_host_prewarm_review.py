"""Reviewing managed engine startup on native, detached and trial sockets."""

import json
from pathlib import Path
import re
import shutil
import socket

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_inference import PRIVATE, warm_profile, wait_ready
from tests.test_rust_host_local import assert_gone, local, simulator

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SCHEMA = "variant1.prewarm-review.v1"
STALE = "prewarm_changed"
INVALID = "invalid_prewarm_request"


def ask(ws, op, rid, error=None, **payload):
    ws.send(json.dumps({"type": f"local:prewarm:{op}", "request_id": rid, **payload}))
    reply = frame(ws, "local:prewarm:result", operation=op, request_id=rid)
    assert PRIVATE not in json.dumps(reply)
    if error:
        assert reply["ok"] is False and reply["error"] == error and "result" not in reply, reply
        return
    assert reply["ok"] is True, reply
    result = reply["result"]
    assert result["schema"] == SCHEMA and result["next_launch_only"] is True
    return result


def review(ws, rid="review", action="enable"):
    result = ask(ws, "review", rid)
    assert result["action"] == action and result["enabled"] is (action == "disable"), result
    if action == "unavailable":
        assert result["remaining_ms"] == 0 and result["review_id"] == ""
        assert result["model"] == result["binary"] == result["projector"] == ""
    else:
        assert re.fullmatch("[0-9a-f]{32}", result["review_id"])
        assert 1 <= result["remaining_ms"] <= 120000
    return result


def decide(ws, choice, rid="confirm", *, approved=True, error=None, **changes):
    command = {"review_id": choice["review_id"], "enabled": not choice["enabled"],
               "approved": approved, **changes}
    result = ask(ws, "confirm", rid, error=error, **command)
    if not error:
        assert result == {"schema": SCHEMA, "review_id": choice["review_id"],
                          "enabled": choice["enabled"] != approved,
                          "changed": approved, "next_launch_only": True}


def test_review_and_decisions_only_change_next_launch(tmp_path, simulator):
    directory, paths, config = warm_profile(tmp_path, simulator)
    original = config.read_bytes()
    saved = json.loads(original)
    starts = directory / "starts"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello", prewarm_review=True)
            first = review(ws)
            assert first["model"] == paths["first"] and first["projector"] == ""
            assert first["binary"] == saved["local"]["binary"]
            decide(ws, first, "back", approved=False)
            decide(ws, first, "replay-back", error=STALE)
            assert config.read_bytes() == original
            current = review(ws, "again")
            assert first["review_id"] != current["review_id"]
            decide(ws, current)
            decide(ws, current, "replay-save", error=STALE)
            saved["local"]["prewarm"] = True
            assert json.loads(config.read_bytes()) == saved
            assert wait_ready(ws, False)["ready"] is False
        host.shutdown()
    assert not starts.exists()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            ready = wait_ready(ws, True)
            assert ready["model"] == paths["first"]
            decide(ws, review(ws, action="disable"))
            assert wait_ready(ws, True)["pid"] == ready["pid"]
            saved["local"]["prewarm"] = False
            assert json.loads(config.read_bytes()) == saved
        host.shutdown()
    assert_gone(directory)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            review(ws)
            wait_ready(ws, False)
        host.shutdown()
    assert len(starts.read_text().splitlines()) == 1
    assert not list(directory.glob("*.request"))


def test_no_implicit_configuration_or_launch_on_first_open(tmp_path):
    with running(tmp_path, mode="native") as host:
        config = tmp_path / "config/llm_config.json"
        before = config.read_bytes() if config.exists() else None
        with host.ws() as ws:
            native_session(ws)
            result = review(ws, action="unavailable")
            decide(ws, result, error=STALE)
        assert (config.read_bytes() if config.exists() else None) == before
        host.shutdown()


@pytest.mark.parametrize("changed", ["binary", "model", "projector", "settings", "runtime"])
def test_approval_rechecks_selected_files_and_saved_settings(tmp_path, simulator, changed):
    directory, paths, config = warm_profile(tmp_path, simulator)
    saved = json.loads(config.read_bytes())
    model = Path(paths["first"])
    projector = model.with_name("mmproj-first.gguf")
    if changed == "projector":
        projector.write_bytes(b"projector")
        saved["local"]["mmproj"] = str(projector)
        config.write_text(json.dumps(saved), encoding="utf-8")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            pending = review(ws)
            if changed in ("settings", "runtime"):
                if changed == "settings":
                    saved["local"]["model"] = paths["second"]
                else:
                    saved["inference"] = {"runtime": "ollama"}
                config.write_text(json.dumps(saved), encoding="utf-8")
            else:
                target = {"binary": directory / simulator.name, "model": model, "projector": projector}[changed]
                assert str(target.resolve()) == pending[changed]
                replacement = target.with_suffix(".swap")
                shutil.copy2(target, replacement)
                replacement.replace(target)
            before = config.read_bytes()
            decide(ws, pending, error=STALE)
            assert config.read_bytes() == before
        host.shutdown()
    assert not (directory / "starts").exists()


def test_proof_is_single_use_exact_and_retired_on_navigation(tmp_path, simulator):
    directory, _, config = warm_profile(tmp_path, simulator)
    before = config.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            sid = native_session(ws)
            native_session(other)
            initial = review(ws)
            decide(other, initial, error=STALE)
            decide(ws, initial, approved=False)
            old = review(ws, "old")
            newer = review(ws, "newer")
            decide(ws, old, "superseded", error=STALE)
            decide(ws, newer, "retired", error=STALE)
            for i, (error, fields) in enumerate([
                (INVALID, {"approved": 1}), (INVALID, {"enabled": "yes"}),
                (INVALID, {"now": True}), (STALE, {"enabled": False}),
                (STALE, {"review_id": "0" * 32}),
            ]):
                pending = review(ws, f"read-{i}")
                decide(ws, pending, f"reject-{i}", error=error, **fields)
                decide(ws, pending, f"retry-{i}", error=STALE)
            ask(ws, "review", "unexpected", error=INVALID, enabled=True)
            decide(ws, review(ws, "same"), "same", error=STALE)
            pending = review(ws, "leaving")
            ws.send('{"type":"chat:session:new","request_id":"navigate"}')
            assert frame(ws, "chat:session")["session"]["id"] != sid
            decide(ws, pending, "after", error=STALE)
            assert config.read_bytes() == before
        host.shutdown()
    assert not (directory / "starts").exists()


def test_concurrent_edits_cannot_restore_a_stale_approval(tmp_path, simulator):
    directory, _, config = warm_profile(tmp_path, simulator)
    before = json.loads(config.read_bytes())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            native_session(ws)
            native_session(other)
            pending = review(ws)
            decide(other, review(other))
            decide(other, review(other, "undo", action="disable"), "undo-confirm")
            assert json.loads(config.read_bytes()) == before
            decide(ws, pending, error=STALE)
            assert json.loads(config.read_bytes()) == before
        host.shutdown()
    assert not (directory / "starts").exists()


def test_no_review_in_detached_or_trial_windows(tmp_path, simulator):
    directory, _, config = warm_profile(tmp_path, simulator)
    before = config.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            pending = review(ws)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello", prewarm_review=False)
                ask(other, "review", "preview", error="main_deck_required")
                decide(other, pending, error="main_deck_required")
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            frame(ws, "hello", prewarm_review=False, trial_profile=True)
            ask(ws, "review", "preview", error="trial_profile")
            decide(ws, pending, error="trial_profile")
        host.shutdown()
    assert before == config.read_bytes()
    assert not (directory / "starts").exists()


def test_legacy_immediate_prewarm_cannot_override_trial_hold(tmp_path, simulator):
    directory, _, config = warm_profile(tmp_path, simulator)
    before = config.read_bytes()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            native_session(ws)
            ws.send('{"type":"local:prewarm:set","value":true,"request_id":"start"}')
            assert frame(ws, "error", request_id="start")["error"] == "trial_profile"
        host.shutdown()
    assert before == config.read_bytes()
    assert not (directory / "starts").exists()


@pytest.mark.parametrize("invalid", ["borrowed", "missing-binary", "missing-model", "no-autostart"])
def test_can_disable_but_cannot_enable_an_unverified_engine(tmp_path, simulator, invalid):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        directory, paths, config = warm_profile(tmp_path, simulator, enabled=True)
        saved = json.loads(config.read_bytes())
        if invalid == "borrowed":
            saved["local"].update({"autostart": False, "port": listener.getsockname()[1]})
        elif invalid == "missing-binary":
            (directory / simulator.name).unlink()
        elif invalid == "missing-model":
            Path(paths["first"]).unlink()
        else:
            del saved["local"]["autostart"]
        config.write_text(json.dumps(saved), encoding="utf-8")
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                native_session(ws)
                pending = review(ws, action="disable")
                assert pending["binary"] == pending["model"] == pending["projector"] == ""
                decide(ws, pending)
                saved["local"]["prewarm"] = False
                assert json.loads(config.read_bytes()) == saved
                current = review(ws, "again", "unavailable")
                decide(ws, current, "force", error=STALE)
            host.shutdown()
        listener.setblocking(False)
        with pytest.raises(BlockingIOError):
            listener.accept()
    assert not (directory / "starts").exists()


def test_engine_ejection_and_selection_retire_existing_reviews(tmp_path, simulator):
    directory, paths, config = warm_profile(tmp_path, simulator, enabled=True, mode="local")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            native_session(ws)
            native_session(other)
            assert wait_ready(ws, True)["model"] == paths["first"]
            before = config.read_bytes()
            pending = review(ws, action="disable")
            local(other, "eject", "stop")
            decide(ws, pending, "after-eject", error=STALE)
            assert config.read_bytes() == before
            pending = review(ws, "second", action="disable")
            rows = local(other, "get", "list")["installed"]
            model = next(item["id"] for item in rows if item["path"] == paths["second"])
            local(other, "activate", "switch", model_id=model)
            changed = config.read_bytes()
            decide(ws, pending, "after-selection", error=STALE)
            assert config.read_bytes() == changed
            assert wait_ready(ws, True)["model"] == paths["second"]
        host.shutdown()
    assert len((directory / "starts").read_text().splitlines()) == 2
    assert_gone(directory)


def test_misleading_model_path_does_not_get_an_enable_proof(tmp_path, simulator):
    directory, paths, config = warm_profile(tmp_path, simulator)
    model = Path(paths["first"])
    renamed = model.with_name("example\u202efugg.gguf")
    model.rename(renamed)
    settings = json.loads(config.read_bytes())
    settings["local"]["model"] = str(renamed)
    config.write_text(json.dumps(settings), encoding="utf-8")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            review(ws, action="unavailable")
        host.shutdown()
    assert not (directory / "starts").exists()
