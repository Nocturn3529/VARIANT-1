"""Exercise owner-bound desktop consent without starting a driver or sending input."""

import hashlib
import json

import pytest

from tests import test_rust_host as harness
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native host")


@pytest.fixture(autouse=True)
def inert(monkeypatch):
    prepare = harness.environment
    monkeypatch.setattr(harness, "environment", lambda *args: {
        **prepare(*args), "VARIANT1_CUA_DRIVER": "disabled",
    })


def register(ws, main=True, channel="desktop"):
    ws.send(json.dumps({"type": f"{channel}:review:register", "request_id": "reviewer"}))
    assert frame(ws, f"{channel}:review:registered", request_id="reviewer")["ok"] is main


def request(ws, sid, provider, ticket="fixture"):
    provider.tool = {"category": "explore", "code": """
try:
    computer.list_windows(query='Fixture 東京')
except Exception:
    print('desktop unavailable')
else:
    raise AssertionError('unexpected desktop access')
"""}
    submit(ws, sid, ticket, "exercise a declined request")


def review(ws, sid, provider):
    request(ws, sid, provider)
    start = frame(ws, "start", session_id=sid)
    event = frame(ws, "desktop:review:request", chat_id=sid, run_id=start["run_id"])
    assert 0 < event["remaining_ms"] <= 120000
    assert event["admission_id"] == start["admission_id"]
    preview = event["preview"]
    assert preview["schema"] == "variant1.desktop-review.v1" and preview["complete"] is True
    assert preview["action"] == "list_windows" and preview["operation_id"]
    assert preview["approval_id"].startswith("desktop_")
    assert preview["kernel_generation"] > 0 and preview["workspace_revision"] >= 0
    for key in ("chat_id", "run_id", "admission_id"):
        assert preview[key] == event[key]
    assert preview["details"] == {
        "window": None, "view_id": None, "target": None, "input": {"query": "Fixture 東京"},
        "include_text": False, "include_screenshot": False,
    }
    assert "binding" not in json.dumps(event)
    digest = preview.pop("preview_digest")
    canonical = json.dumps(preview, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    assert hashlib.sha256(canonical).hexdigest() == digest
    return {
        **{k: event[k] for k in ("chat_id", "run_id", "admission_id", "request_id")},
        "type": "desktop:review:response", "approval_id": preview["approval_id"],
        "preview_digest": digest, "approved": False,
    }


def answer(ws, response, accepted=False):
    ws.send(json.dumps(response))
    channel = response["type"].split(":")[0]
    result = frame(ws, f"{channel}:review:ack", request_id=response["request_id"])
    assert result["accepted"] is accepted
    assert result["approved"] is False


def test_desktop_consent_is_separate_and_main_owner_only(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws, channel="patch")
        request(ws, sid, provider, "no-reviewer")
        finish(ws, sid, "no-reviewer")
        assert "desktop unavailable" in worker_reply(provider)["text"]
        register(ws)
        response = review(ws, sid, provider)
        with host.ws() as other, host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert native_session(other) == sid
            register(other)
            frame(detached, "hello")
            register(detached, False)
            answer(other, response)
            answer(detached, response)
        answer(ws, dict(response, type="patch:review:response"))
        answer(ws, response, accepted=True)
        frame(ws, "run:settled", run_id=response["run_id"])
        answer(ws, response)
        assert len(provider.calls) == 4
        assert "desktop unavailable" in worker_reply(provider)["text"]
        wire = json.dumps(provider.calls)
        for key in ("preview_digest", "approval_id"):
            assert response[key] not in wire and response[key] not in host.log.read_text()


@pytest.mark.parametrize("mismatch", ["preview_digest", "approval_id", "admission_id", "run_id", "chat_id"])
def test_stale_desktop_answer_retires_request(tmp_path, provider, mismatch):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws)
        response = review(ws, sid, provider)
        answer(ws, dict(response, **{mismatch: "mismatch"}))
        frame(ws, "run:settled", run_id=response["run_id"])
        answer(ws, response)
        assert "desktop unavailable" in worker_reply(provider)["text"]


@pytest.mark.parametrize("event", ["switch", "stop", "disconnect"])
def test_desktop_owner_loss_closes_request_without_replay(tmp_path, provider, event):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws)
        response = review(ws, sid, provider)
        if event == "disconnect":
            ws.close()
            with host.ws() as replacement:
                assert native_session(replacement) == sid
                register(replacement)
                answer(replacement, response)
            return
        if event == "switch":
            ws.send('{"type":"chat:session:new","request_id":"away"}')
        else:
            ws.send(json.dumps({"type": "cancel", "session_id": sid, "run_id": response["run_id"],
                                "admission_id": response["admission_id"]}))
        frame(ws, "run:settled", run_id=response["run_id"])
        answer(ws, response)
