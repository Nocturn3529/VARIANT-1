"""A partially received local trigger must respect the shutdown decision."""

import json
from contextlib import closing
from http.client import HTTPConnection

import pytest

from tests.test_rust_host import BINARY, automation_result, native_session, provider, running
from tests.test_rust_host_profile_trial import _jobs
from tests.test_rust_host_webhooks import create


pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


@pytest.mark.parametrize("authorized", [False, True])
def test_shutdown_decides_pending_webhook_before_responding(tmp_path, provider, authorized):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
        prior = _jobs(tmp_path)
        path = "/hook/" + task["webhook_token"]
        payload = b"unfinished fixture"
        key = "shutdown-boundary"
        with closing(HTTPConnection("127.0.0.1", host.info["port"], timeout=4)) as stream:
            stream.putrequest("POST", path)
            stream.putheader("Expect", "100-continue")
            stream.putheader("Content-Length", str(len(payload)))
            stream.putheader("Idempotency-Key", key)
            stream.endheaders()
            with stream.sock.makefile("rb") as incoming:
                assert incoming.readline().split()[1] == b"100"
                while (line := incoming.readline()) != b"\r\n":
                    assert line
            decision = host.call("POST", "/shutdown", headers=host.auth if authorized else {})
            assert decision.status_code == (202 if authorized else 401)
            stream.send(payload)
            with stream.getresponse() as result:
                response = result.read()
                assert result.status == (503 if authorized else 202), response
        if authorized:
            assert host.proc.wait(timeout=12) == 0
            assert _jobs(tmp_path) == prior
            assert not provider.calls
        else:
            job = json.loads(response)["work_job_id"]
            assert automation_result(ws, task["id"], job)["status"] == "ok"
            assert len(provider.calls) == 1
            host.shutdown()
    if authorized:
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            native_session(ws)
            assert not provider.calls
            assert _jobs(tmp_path) == prior
            receipt = host.call("POST", path, headers={"Idempotency-Key": key}, content=payload)
            assert receipt.status_code == 202
            assert automation_result(ws, task["id"], receipt.json()["work_job_id"])["status"] == "ok"
            assert len(provider.calls) == 1
            host.shutdown()
