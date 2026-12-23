"""Real native task admission and recovery through an isolated Python work store."""

import json

import pytest

from tests.host.test_host import BINARY, automation_result, frame, native_session, provider, running
from tests.profiles.test_profile_trial import TRIAL, _jobs
from tests.browser.test_webhooks import create


requires_host = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


@requires_host
def test_trial_webhook_does_not_reserve_a_key_or_defer_dispatch_to_normal_start(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
    document = tmp_path / "config/automations.json"
    original = document.read_bytes()
    prior = _jobs(tmp_path)
    path = "/hook/" + task["webhook_token"]
    headers = {"Idempotency-Key": "across-starts"}
    with running(tmp_path, mode=TRIAL) as host:
        assert host.call("POST", path, headers=headers, content=b"trial").status_code == 503
        host.shutdown()
    assert _jobs(tmp_path) == prior
    assert document.read_bytes() == original
    assert not provider.calls
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert _jobs(tmp_path) == prior
        assert not provider.calls
        result = host.call("POST", path, headers=headers, content=b"normal")
        assert result.status_code == 202
        job = result.json()["work_job_id"]
        assert automation_result(ws, task["id"], job)["status"] == "ok"
    with running(tmp_path, mode="native") as host:
        assert host.call("POST", path, headers=headers, content=b"normal").json() == result.json()
        host.shutdown()
    assert len(provider.calls) == 1
