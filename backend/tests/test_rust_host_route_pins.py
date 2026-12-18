import json
import time

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_credentials import FIRST, SECOND, command, safe, selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


@pytest.mark.parametrize("tool", [False, True])
def test_replaced_account_discards_a_pending_response_before_output_or_tools(tmp_path, provider, selected, tool):
    with running(tmp_path, mode="native") as host:
        with host.ws() as chat, host.ws() as operator:
            sid = native_session(chat)
            frame(operator, "hello")
            command(operator, "set", "add", "custom-fixture", key=FIRST)
            provider.authorization = "Bearer " + FIRST
            if tool:
                provider.tool = {"category": "explore", "code": "print('must not run')"}
            submit(chat, sid, "original", "hold")
            started = frame(chat, "start", ticket_id="original")
            assert provider.hold.wait(5)
            try:
                command(operator, "set", "rotate", "custom-fixture", key=SECOND)
            finally:
                provider.release.set()
            events = []
            deadline = time.monotonic() + 12
            while True:
                message = safe(json.loads(chat.recv(timeout=max(.1, deadline - time.monotonic()))))
                events.append(message)
                if message["type"] == "run:settled" and message["run_id"] == started["run_id"]:
                    break
            assert not any(m["type"] in {"token", "thinking", "tool:call", "tool:result",
                                         "provider-recovery:offer"} for m in events)
            assert any(m["type"] == "done" and m["status"] == "error" for m in events)
            assert any(m["type"] == "model:request_manifest" and m["outcome"] == "failed"
                       for m in events)
            assert "must not run" not in json.dumps(events)
            assert len(provider.calls) == 1 and provider.auth_checks == [True]
            provider.tool = None
            provider.authorization = "Bearer " + SECOND
            submit(chat, sid, "fresh", "new admission")
            assert finish(chat, sid, "fresh") == "Answer from test-A"
            assert len(provider.calls) == 2 and provider.auth_checks == [True, True]
            assert "must not run" not in json.dumps(provider.calls[1])
        host.shutdown()


def test_unrelated_credential_edit_preserves_the_selected_provider(tmp_path, provider, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as chat, host.ws() as operator:
            sid = native_session(chat)
            frame(operator, "hello")
            command(operator, "set", "add", "custom-fixture", key=FIRST)
            provider.authorization = "Bearer " + FIRST
            submit(chat, sid, "original", "hold")
            assert provider.hold.wait(5)
            try:
                command(operator, "set", "other", "openai", key=SECOND)
            finally:
                provider.release.set()
            assert finish(chat, sid, "original") == "Answer from test-A"
            assert provider.auth_checks == [True] and len(provider.calls) == 1
        host.shutdown()
