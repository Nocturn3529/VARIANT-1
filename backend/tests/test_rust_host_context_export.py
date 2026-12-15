"""Confirm saved-context exports over the native socket without submitting a turn."""

import hashlib
import json
import os
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def saved_view(tmp_path):
    profile = tmp_path / "profile"
    profile.mkdir()
    with running(profile, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        ws.send(json.dumps({"type": "external-context:request", "operation": "capture",
                            "request_id": "save", "chat_id": chat}))
        saved = frame(ws, "external-context:result", operation="capture", request_id="save", chat_id=chat)
        assert saved["ok"] is True
        view = saved["result"]["view_id"]
        yield profile, ws, chat, view
        host.shutdown()


def export(saved_view, ticket, path, *, omit=(), **changes):
    _, ws, chat, view = saved_view
    request = {"type": "external-context:request", "operation": "export", "request_id": ticket,
               "chat_id": chat, "view_id": view, "user_initiated": True, "format": "markdown",
               "path": str(path), "approved_path": str(path), "overwrite": False, **changes}
    for key in omit:
        del request[key]
    ws.send(json.dumps(request))
    return frame(ws, "external-context:result", operation="export", request_id=ticket, chat_id=chat)


def refused(reply, path, code="context_export_refused"):
    assert reply["ok"] is False and "result" not in reply
    assert reply["error"]["code"] == code and "outcome_unconfirmed" not in reply
    assert str(path) not in json.dumps(reply, ensure_ascii=False)
    assert Path(path).name not in reply["error"]["message"]


def test_export_confirms_only_the_requested_new_file(tmp_path, saved_view):
    _, _, chat, view = saved_view
    path = tmp_path / "saved Δ.jsonl"
    reply = export(saved_view, "save-file", path, session_id=chat, format="jsonl", omit=("overwrite",))
    assert reply["ok"] is True and "outcome_unconfirmed" not in reply
    receipt = reply["result"]
    assert receipt["view_id"] == view and receipt["format"] == "jsonl"
    assert Path(receipt["path"]).samefile(path)
    original = path.read_bytes()
    assert receipt["bytes"] == len(original) > 0
    assert receipt["sha256"] == hashlib.sha256(original).hexdigest()
    refused(export(saved_view, "occupied", path), path, "context_export_exists")
    refused(export(saved_view, "overwrite", path, overwrite=True), path)
    assert path.read_bytes() == original


def test_export_requires_explicit_chat_and_exact_approval(tmp_path, saved_view):
    _, _, chat, _ = saved_view
    path = tmp_path / "do-not-export.md"
    for ticket, changes in [
        ("no-owner", {"omit": ("chat_id",)}),
        ("session-only", {"omit": ("chat_id",), "session_id": chat}),
        ("other-chat", {"chat_id": "elsewhere"}),
        ("other-session", {"session_id": "elsewhere"}),
        ("automatic", {"user_initiated": False}),
        ("other-path", {"approved_path": str(tmp_path / "other.md")}),
        ("overwrite", {"overwrite": True}),
    ]:
        refused(export(saved_view, ticket, path, **changes), path)
        assert not path.exists() and not (tmp_path / "other.md").exists()


def test_export_never_reinterprets_the_approved_filename(tmp_path, saved_view):
    folder = tmp_path / "destination"
    folder.mkdir()
    sep = os.sep
    # Keep the original string through serialization, including the trailing separator.
    for index, suffix in enumerate(("saved.md" + sep, "saved.md" + sep + ".", "." + sep + "saved.md",
                                    sep + "saved.md", "line\nbreak.md", "order\u202e.md", "   ")):
        raw = str(folder) + sep + suffix
        refused(export(saved_view, f"exact-{index}", raw), raw)
        assert not list(folder.iterdir())


def test_export_protects_the_whole_active_profile(saved_view):
    profile, _, _, _ = saved_view
    for folder in (profile, profile / "config", profile / "data"):
        assert folder.is_dir()
        path = folder / "private-context.md"
        refused(export(saved_view, "private-" + folder.name, path), path)
        assert not path.exists()
        alias = folder.with_name(folder.name.upper())
        if alias.is_dir() and alias.samefile(folder):
            refused(export(saved_view, "alias-" + folder.name, alias / path.name), path)
            assert not path.exists()


def test_export_capability_requires_a_native_main_window(tmp_path):
    profile = tmp_path / "profile"
    profile.mkdir()
    for mode in ("native", "native-trial"):
        with running(profile, mode=mode) as host, host.ws() as ws:
            hello = frame(ws, "hello", service_runtime="native", view_role="main")
            assert hello["trial_profile"] is (mode == "native-trial")
            assert hello["context_export"] is True
            ws.send('{"type":"chat:sessions"}')
            chat = frame(ws, "chat:sessions")["active_id"]
            with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
                pinned = frame(detached, "hello", view_role="detached_chat")
                assert pinned["context_export"] is False
                assert pinned["trial_profile"] == hello["trial_profile"]
            host.shutdown()
