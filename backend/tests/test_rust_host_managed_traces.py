"""Private managed tracing with an offline model, loopback pages and isolated profiles."""

import json
import re

import pytest

from tests.test_rust_host import frame, native_session, provider, running, submit
from tests.test_rust_host_browser_history import JOURNAL
from tests.test_rust_host_browser_settings import register, request
from tests.test_rust_host_managed_browser import CHOICE, choose, pytestmark, site, tool

HEX = re.compile(r"[0-9a-f]{48}")


def arm(ws, chat, revision=0):
    request(ws, "arm", "selection:set", chat_id=chat, scope="chat", confirmed=True,
            selection=CHOICE, expected_revision=revision, allow_next_trace=True)
    result = frame(ws, "browser:selection:result", chat_id=chat, request_id="arm")
    assert result["ok"] and result["selection"] == CHOICE, result
    grant = result["trace"]
    assert grant["state"] == "armed" and grant["chat_id"] == chat
    assert grant["requires_share"] is True and 0 < grant["remaining_ms"] <= 120000
    assert all(HEX.fullmatch(grant[k]) for k in ["review_id", "trace_id"])
    assert grant["run_id"] == grant["admission_id"] == grant["sha256"] == "" and grant["bytes"] == 0
    return grant


def decide(ws, status, ticket, share, expected, **changes):
    payload = {k: status[k] for k in ("trace_id", "review_id", "chat_id", "run_id", "admission_id")}
    if share:
        payload.update(sha256=status["sha256"], bytes=status["bytes"])
    payload.update(changes)
    request(ws, ticket, "trace:decision", share=share, **payload)
    ack = frame(ws, "browser:trace:ack", request_id=ticket, chat_id=payload["chat_id"])
    assert ack["accepted"] is expected and ack["review_id"] == payload["review_id"]
    assert ack["trace_id"] == payload["trace_id"]


def transition(ws, grant, run, provider, state):
    while True:
        message = json.loads(ws.recv(timeout=35))
        if message["type"] == "run:settled":
            raise AssertionError((state, provider.calls[-1]["messages"][-1]))
        if message["type"] == "browser:trace:status":
            break
    assert message["state"] == state, message
    assert message["chat_id"] == grant["chat_id"] and message["trace_id"] == grant["trace_id"]
    assert message["requires_share"] is True and 0 < message["remaining_ms"] <= 120000
    assert HEX.fullmatch(message["review_id"]) and message["review_id"] != grant["review_id"]
    for field in ("admission_id", "run_id"):
        assert message[field] == run[field] and HEX.fullmatch(message[field])
    return message


def closed(ws, status):
    result = frame(ws, "browser:trace:status", trace_id=status["trace_id"], review_id=status["review_id"])
    assert result["state"] == "closed" and not result["remaining_ms"]
    assert not result["bytes"] and result["sha256"] == ""


def record(ws, chat, provider, url, body, ticket="record"):
    provider.tool = {"category": "explore", "code": f"""
import hashlib, io, zipfile
page = browser.new_page(url={url!r})
owner = page.session
assert not owner.history('traces')
trace = owner.start_trace("local report")
assert trace.state == "recording" and trace.get("artifact") is None
page.observe().elements[0].fill('sample-only')
{body}
"""}
    submit(ws, chat, ticket, ticket)
    return frame(ws, "start", ticket_id=ticket)


def result(ws, provider, run):
    frame(ws, "run:settled", run_id=run["run_id"])
    return json.loads(provider.calls[-1]["messages"][-1]["content"])["text"]


@pytest.mark.parametrize("share", [True, False])
def test_private_recording_requires_new_review_of_exact_zip(tmp_path, provider, site, share):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        request(ws, "catalog", "settings:get")
        catalog = frame(ws, "browser:settings", request_id="catalog")["catalog"]
        assert catalog["managed_trace_review"] == 1 and catalog["trace_requires_share"] is True
        grant = arm(ws, chat)
        assert not visits
        body = """
done = trace.stop()
assert done.state == 'completed'
blob = done.artifact
assert blob.id == done['artifact'].ref == done.artifact_ref
raw = blob.read_bytes()
assert len(raw) == done.bytes and blob.ref.endswith(hashlib.sha256(raw).hexdigest())
with zipfile.ZipFile(io.BytesIO(raw)) as data:
    assert b'sample-only' in data.read('trace.trace')
rows = owner.history("traces", operation_id=done.operation_id)
assert len(rows) == 1 and rows[0].id == trace.id
assert rows[0].artifact.read_bytes() == raw
print('confirmed', hashlib.sha256(raw).hexdigest(), len(raw))
""" if share else """
done = trace.stop()
assert done.state == 'discarded'
assert done.get('artifact') is None and not owner.history('traces')
print('discarded')
"""
        run = record(ws, chat, provider, url, body)
        first = transition(ws, grant, run, provider, "recording")
        review = transition(ws, first, run, provider, "awaiting_share")
        assert 1 <= review["bytes"] <= 268435456 and re.fullmatch(r"[0-9a-f]{64}", review["sha256"])
        assert len(provider.calls) == 1
        assert not list(tmp_path.rglob(review["sha256"]))
        with host.ws() as other:
            assert native_session(other) == chat
            decide(other, review, "not-owner", True, False)
        decide(ws, first, "superseded", False, False)
        decide(ws, review, "wrong-run", True, False, run_id="0" * 48)
        decide(ws, review, "wrong-admission", True, False, admission_id="0" * 48)
        decide(ws, review, "wrong-digest", True, False, sha256="0" * 64)
        decide(ws, review, "ambiguous", True, False, allowed=True)
        decide(ws, review, "wrong-size", True, False, bytes=review["bytes"] + 1)
        assert len(provider.calls) == 1
        decide(ws, review, "final", share, True)
        closed(ws, review)
        out = result(ws, provider, run)
        assert out.strip() == (f"confirmed {review['sha256']} {review['bytes']}" if share else "discarded"), out
        decide(ws, review, "repeat", True, False)
        assert len(provider.calls) == 2 and len(visits) == 1
        assert bool(list(tmp_path.rglob(review["sha256"]))) is share
        host.shutdown()
    ledger = (tmp_path / JOURNAL).read_bytes()
    for value in [review["review_id"], "sample-only", "local report", review["sha256"]]:
        assert value.encode() not in ledger


def test_replacement_and_discard_remove_permission_without_starting_a_context(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        request(ws, "unregistered", "selection:set", chat_id=chat, scope="chat", confirmed=True,
                selection=CHOICE, expected_revision=0, allow_next_trace=True)
        assert not frame(ws, "browser:selection:result", request_id="unregistered")["ok"]
        register(ws)
        request(ws, "all", "selection:set", scope="default", confirmed=True,
                selection=CHOICE, expected_revision=0, allow_next_trace=True)
        assert not frame(ws, "browser:selection:result", request_id="all")["ok"]
        grant = arm(ws, chat)
        decide(ws, grant, "no-zip", True, False)
        decide(ws, grant, "revoke", False, True)
        closed(ws, grant)
        decide(ws, grant, "twice", False, False)
        replacement = arm(ws, chat, 1)
        assert replacement["trace_id"] != grant["trace_id"]
        assert choose(ws, chat, 2)["ok"]
        decide(ws, replacement, "previous", False, False)
        assert not visits and not provider.calls
        out = tool(ws, provider, chat, "off", f"""
page = browser.new_page(url={url!r})
assert 'start_trace' not in dir(page.session)
assert not page.session.history('traces')
print("disabled")
""")
        assert out.strip() == "disabled", out
        new = arm(ws, chat, 3)
        ws.send(json.dumps({"type": "chat:session:new", "request_id": "navigate"}))
        other = frame(ws, "chat:session")["session"]["id"]
        assert chat != other
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        assert frame(ws, "chat:session")["session"]["id"] == chat
        decide(ws, new, "old-chat", False, False)
        host.shutdown()


def test_recording_can_be_stopped_without_exporting_or_rearming(tmp_path, provider, site):
    url, _ = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        grant = arm(ws, chat)
        barrier = tmp_path / "after-stop"
        body = f"""
from pathlib import Path
from time import sleep
for i in range(300):
    if Path({str(barrier)!r}).is_file():
        break
    sleep(.025)
else:
    raise AssertionError("stop unavailable")
try:
    trace.stop()
    raise AssertionError("reused trace")
except RuntimeError:
    pass
assert not owner.history("traces")
print("no-export")
"""
        provider.tool = {"category": "explore", "code": f"""
page = browser.new_page(url={url!r})
owner = page.session
trace = owner.start_trace(options={{'snapshots':False,'screenshots':False}})
{body}
"""}
        submit(ws, chat, "stop", "test an explicit stop")
        run = frame(ws, "start", ticket_id="stop")
        started = transition(ws, grant, run, provider, "recording")
        decide(ws, started, "no-upload", False, True)
        closed(ws, started)
        barrier.touch()
        out = result(ws, provider, run)
        assert out.strip() == "no-export", out
        assert len(provider.calls) == 2
        host.shutdown()


@pytest.mark.parametrize("event", ["cancel", "disconnect", "replacement", "navigate"])
def test_share_is_revoked_when_an_active_owner_or_run_changes(tmp_path, provider, site, event):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        grant = arm(ws, chat)
        run = record(ws, chat, provider, url, "print(trace.stop().state)")
        first = transition(ws, grant, run, provider, "recording")
        review = transition(ws, first, run, provider, "awaiting_share")
        if event == "cancel":
            ws.send(json.dumps({"type": "cancel", "session_id": chat, "run_id": run["run_id"],
                                "admission_id": run["admission_id"]}))
            frame(ws, "cancelling", accepted=True)
            frame(ws, "run:settled", run_id=run["run_id"], status="cancelled")
            assert len(provider.calls) == 1
            decide(ws, review, "after-cancel", True, False)
        elif event == "navigate":
            ws.send(json.dumps({"type": "chat:session:new", "request_id": "move"}))
            assert frame(ws, "chat:session")["session"]["id"] != chat
            ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
            assert frame(ws, "chat:session")["session"]["id"] == chat
            decide(ws, review, "after-return", True, False)
        else:
            if event == "disconnect":
                ws.close()
            with host.ws() as second:
                assert native_session(second) == chat
                register(second)
                decide(second, review, "after-owner", True, False)
                if event == "replacement":
                    decide(ws, review, "former-owner", True, False)
        host.shutdown()
    assert not list(tmp_path.rglob(review["sha256"]))
    assert len(visits) == 1
    assert review["review_id"] not in json.dumps(provider.calls)
    assert review["sha256"] not in json.dumps(provider.calls)


def test_one_direct_admission_consumes_unused_grant(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        grant = arm(ws, chat)
        submit(ws, chat, "unused", "no browsing")
        event = frame(ws, "start", ticket_id="unused")
        seen = set()
        while len(seen) < 2:
            status = json.loads(ws.recv(timeout=15))
            if status["type"] == "browser:trace:status":
                assert status["review_id"] == grant["review_id"] and status["state"] == "closed"
                seen.add("closed")
            elif status["type"] == "run:settled":
                assert status["run_id"] == event["run_id"]
                seen.add("settled")
        assert not visits
        out = tool(ws, provider, chat, "later", f"""
page = browser.new_page(url={url!r})
assert 'start_trace' not in dir(page.session)
print('unavailable')
""")
        assert out.strip() == "unavailable", out
        assert len(visits) == 1
        host.shutdown()
