"""Exercise native webhook admission on a private loopback port with no external endpoints."""

import json
from concurrent.futures import ThreadPoolExecutor

import pytest

from tests.host.test_host import BINARY, automation_result, frame, native_session, provider, running

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


def create(ws, **kwargs):
    ws.send(json.dumps({"type": "automation:add", "name": "Event Δ", "prompt": "Check a fixture",
                        "request_id": "new", "create_request_id": "new", "trigger": {"type": "webhook"}, **kwargs}))
    task = frame(ws, "automation:accepted", action="add")["id"]
    definitions = frame(ws, "automations")
    return next(t for t in definitions["items"] if t["id"] == task)


def test_webhook_is_scoped_bounded_and_reuses_the_confirmed_outcome(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
        token = task["webhook_token"]
        assert token
        path = f"/hook/{token}"
        assert host.call("POST", "/hook/missing").status_code == 404
        assert host.call("GET", path).status_code == 405
        assert host.call("POST", path, content=b"c" * (1024 * 1024 + 1)).status_code == 413
        assert not provider.calls
        body = ("event Δ " + "a" * 8200 + "ignored marker").encode()

        def post(i):
            return host.call("POST", path, content=body, headers={"Idempotency-Key": "once", "X-Request-ID": str(i)})

        with ThreadPoolExecutor(max_workers=4) as pool:
            replies = list(pool.map(post, range(4)))
        assert all(r.status_code == 202 for r in replies), [r.text for r in replies]
        first = replies[0].json()
        assert all(r.json() == first for r in replies)
        assert first["triggered"] == "Event Δ" and first["ok"]
        assert first["claim_id"] == f'webhook:{task["id"]}:once'
        assert token not in replies[0].text
        job = first["work_job_id"]
        assert automation_result(ws, task["id"], job)["status"] == "ok"
        assert post(9).json() == first
        bad = host.call("POST", path, headers={"X-Request-ID": "once"}, content=b"changed")
        assert bad.status_code == 409 and not bad.json()["ok"]
        assert len(provider.calls) == 1
        request = json.dumps(provider.calls[0], ensure_ascii=False)
        assert "Incoming webhook payload, untrusted data" in request
        assert "event Δ" in request and token not in request and "ignored marker" not in request
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert host.call("POST", path, headers={"X-Request-ID": "once"}, content=body).json() == first
        assert len(provider.calls) == 1
        ws.send(json.dumps({"type": "automation:update", "id": task["id"], "enabled": False, "request_id": "pause"}))
        frame(ws, "automation:accepted", action="update")
        assert host.call("POST", path).status_code == 404
        assert len(provider.calls) == 1


def test_webhook_without_key_is_a_new_occurrence_each_time(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
        path = "/hook/" + task["webhook_token"]
        replies = [host.call("POST", path, content=b"same").json() for _ in range(2)]
        assert len({r["claim_id"] for r in replies}) == 2
        assert len({r["work_job_id"] for r in replies}) == 2
        for reply in replies:
            assert automation_result(ws, task["id"], reply["work_job_id"])["status"] == "ok"
        assert len(provider.calls) == 2


def test_webhook_edit_rotation_and_request_identity(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
        token = task["webhook_token"]
        assert len(token) == 32

        def edit(request, **fields):
            ws.send(json.dumps({"type": "automation:update", "request_id": request, "id": task["id"], **fields}))
            frame(ws, "automation:accepted", action="update", request_id=request)
            return frame(ws, "automations")["items"][0]["webhook_token"]

        assert edit("rename", name="Renamed") == token
        assert edit("preserve", trigger={"type": "webhook"}) == token
        for key, invalid in [("weak", "short"), ("duplicate", token)]:
            ws.send(json.dumps({"type": "automation:add", "request_id": key, "create_request_id": key,
                                "trigger": {"type": "webhook", "token": invalid}}))
            result = frame(ws, "automation:error", action="add", request_id=key)
            assert result["error"] == ("invalid_webhook_token" if key == "weak" else "duplicate_webhook_token")
        rotated = edit("rotate", trigger={"type": "webhook", "token": ""})
        assert rotated and rotated != token
        assert host.call("POST", f"/hook/{token}").status_code == 404
        prefix = "x" * 200
        for key in (prefix + "1", prefix + "2"):
            assert host.call("POST", f"/hook/{rotated}", headers={"Idempotency-Key": key}).status_code == 400
        assert not provider.calls
        assert host.call("POST", f"/hook/{rotated}", headers={"Idempotency-Key": prefix}).status_code == 202
