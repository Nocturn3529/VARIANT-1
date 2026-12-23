"""Real native listener, isolated profiles and no OS permission prompts."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_delayed_active_input_does_not_become_a_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "sent", "original")
        turn = frame(ws, "start", session_id=chat)
        frame(ws, "run:settled", run_id=turn["run_id"])
        for index, fields in enumerate((
            {"run_id": turn["run_id"]},
            {"admission_id": turn["admission_id"]},
            {"delivery": "follow_up"},
            {"delivery": "steer", "run_id": turn["run_id"], "admission_id": turn["admission_id"]},
        )):
            msg = {"type": "chat", "session_id": chat, "text": "late", "client_id": "input",
                   "ticket_id": f"late-{index}", "request_id": f"late-{index}", **fields}
            ws.send(json.dumps(msg))
            frame(ws, "chat:queue_rejected", accepted=False, session_id=chat, error="stale_run",
                  ticket_id=msg["ticket_id"], request_id=msg["request_id"], client_id="input")
        submit(ws, chat, "next", "next")
        assert finish(ws, chat, "next") == "Answer from test-A"
        assert len(provider.calls) == 2
        assert [m["content"] for m in provider.calls[-1]["messages"] if m["role"] == "user"][:-1] == ["original"]


def test_scoped_live_catalog_and_prompt_stay_out_of_history(tmp_path, provider):
    folder = tmp_path / "workspace & example"
    folder.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        ws.send(json.dumps({"type": "chat:project:set", "chat_id": chat, "request_id": "bind", "root": str(folder)}))
        frame(ws, "chat:project:result", ok=True, request_id="bind")
        ws.send('{"type":"tools:get","request_id":"status"}')
        state = frame(ws, "tools", request_id="status")
        flags = {row["name"]: row for row in state["items"]}
        assert flags["apply_patch"]["disabled_reason"] == "approval_unavailable"
        assert flags["browser"]["disabled_reason"] == "no_browser"
        assert not provider.calls
        submit(ws, chat, "first", "read_file")
        finish(ws, chat, "first")
        messages = provider.calls[-1]["messages"]
        assert messages[0]["role"] == "system"
        assert "ipython" in messages[0]["content"] and "workspace &amp;" not in messages[0]["content"]
        current = messages[-1]["content"]
        assert current.startswith("read_file\n\n---\n") and chat in current
        assert "<cwd>" in current and "workspace &amp; example" in current
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        transcript = frame(ws, "chat:session")["session"]["messages"]
        assert [msg["text"] for msg in transcript] == ["read_file", "Answer from test-A"]
        assert "<variant1_current_context>" not in json.dumps(transcript)
        submit(ws, chat, "again", "continue")
        finish(ws, chat, "again")
        followup = provider.calls[-1]["messages"]
        assert followup[0] == messages[0]
        assert followup[1]["content"] == "read_file"
        assert json.dumps(followup).count("<variant1_current_context>") == 2


def test_main_and_detached_desktop_status_do_not_request_permissions(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        ws.send('{"type":"desktop:status","request_id":"read"}')
        status = frame(ws, "desktop:status", request_id="read", ok=True)
        assert "permission_request" not in status
        assert status["driver"]["state"] in ("stopped", "unavailable")
        ws.send('{"type":"desktop:permissions:request","request_id":"automatic"}')
        assert frame(ws, "desktop:status", request_id="automatic", ok=False)["error"]["code"] == "desktop_permission_denied"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            detached.send('{"type":"desktop:status","request_id":"detached-read"}')
            assert not frame(detached, "desktop:status", request_id="detached-read")["can_request_permissions"]
            detached.send('{"type":"desktop:permissions:request","request_id":"detached","user_initiated":true}')
            frame(detached, "desktop:status", request_id="detached", ok=False)
        assert host.proc.poll() is None
