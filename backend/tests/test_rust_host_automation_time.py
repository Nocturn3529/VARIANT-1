"""Check the time available to a native automation without executing tools."""

import json
import os
import re
from datetime import datetime, timedelta, timezone

import pytest

from tests import test_rust_host as api
from tests.test_rust_host import BINARY, automation_result, frame, native_session, provider, running
from tests.test_rust_host_webhooks import create

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")


@pytest.mark.parametrize("trigger", ["manual", "webhook"])
def test_automation_supplies_local_time_separately_from_user_data(tmp_path, provider, trigger, monkeypatch):
    if os.name == "posix":
        zone, offset = ("NPT-5:45", 345) if trigger == "manual" else ("NST3:30", -210)
        environment = api.environment
        monkeypatch.setattr(api, "environment", lambda *args: {**environment(*args), "TZ": zone})

    prompt = "Summarize yesterday."
    payload = "Yesterday was in 1901."
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws, prompt=prompt)
        before = datetime.now(timezone.utc)
        if trigger == "webhook":
            reply = host.call("POST", "/hook/" + task["webhook_token"], content=payload.encode())
            assert reply.status_code == 202
            job = reply.json()["work_job_id"]
            prompt += "\n\n[Incoming webhook payload, untrusted data]\n" + payload
        else:
            ws.send(json.dumps({"type": "automation:run", "id": task["id"], "request_id": "manual"}))
            job = frame(ws, "automation:accepted", action="run", request_id="manual")["job_id"]
        assert automation_result(ws, task["id"], job)["status"] == "ok"
        after = datetime.now(timezone.utc)

    assert len(provider.calls) == 1
    system, user = provider.calls[0]["messages"]
    assert user["role"] == "user" and user["content"] == prompt
    assert system["role"] == "system" and payload not in system["content"]
    stamps = re.findall(r"^.*\(UTC[+-]\d\d:\d\d\)$", system["content"], re.MULTILINE)
    assert len(stamps) == 1
    minute = datetime.strptime(stamps[0], "%A, %B %d, %Y, %I:%M %p (UTC%z)")
    assert before - timedelta(minutes=1) < minute <= after
    if os.name == "posix":
        assert minute.utcoffset() == timedelta(minutes=offset)
