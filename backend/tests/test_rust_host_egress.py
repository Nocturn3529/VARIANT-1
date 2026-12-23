"""Exercise the cloud request boundary over a disposable loopback provider."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_credentials import FIRST, SECOND, command, selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SYNTHETIC = "sk-" + "fictionalFixture" * 2


def test_selected_auth_is_header_only_and_other_known_values_are_masked(tmp_path, provider, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        command(ws, "set", "key", "custom-fixture", key=FIRST)
        command(ws, "set", "other", "openai", key=SECOND)
        provider.authorization = "Bearer " + FIRST
        submit(ws, sid, "masked", f"Values {FIRST} then {SECOND} Δ")
        assert finish(ws, sid, "masked") == "Answer from test-A"
        submit(ws, sid, "continued", "Use the prior answer")
        assert finish(ws, sid, "continued") == "Answer from test-A"
        assert provider.auth_checks == [True, True]
        for body in provider.calls:
            wire = json.dumps(body, ensure_ascii=False)
            assert FIRST not in wire and SECOND not in wire
            assert "Values {{VARIANT1_SECRET:provider}} then {{VARIANT1_SECRET:provider}} Δ" in wire


def test_unrecognized_credential_stops_before_dispatch_and_no_automatic_retry(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "blocked", "Avoid sharing " + SYNTHETIC)
        run = frame(ws, "start", session_id=sid, ticket_id="blocked")["run_id"]
        reply = frame(ws, "done", run_id=run, durable=True, status="error")
        assert reply["text"] == "A possible secret was found. Start a new chat without it or switch to a local model."
        assert SYNTHETIC not in reply["text"]
        frame(ws, "run:settled", run_id=run)
        assert not provider.calls
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert not provider.calls
        submit(ws, sid, "fresh", "New message without a credential")
        current = frame(ws, "start", session_id=sid, ticket_id="fresh")
        answer = frame(ws, "done", run_id=current["run_id"], durable=True)
        assert answer["status"] == "error" and answer["text"] == reply["text"]
        frame(ws, "run:settled", run_id=current["run_id"])
        assert not provider.calls
        ws.send(json.dumps({"type": "chat:session:new", "request_id": "new"}))
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        assert other != sid
        submit(ws, other, "clean", "New message without a credential")
        assert finish(ws, other, "clean") == "Answer from test-A"
        assert len(provider.calls) == 1 and SYNTHETIC not in json.dumps(provider.calls)
    assert SYNTHETIC not in (tmp_path / "host.log").read_text()


def test_placeholder_stays_readable_without_secret_substitution(tmp_path, provider, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        command(ws, "set", "key", "custom-fixture", key=FIRST)
        provider.authorization = "Bearer " + FIRST
        text = "Explain {{VARIANT1_SECRET:provider}} and example-api-key"
        submit(ws, sid, "safe", text)
        assert finish(ws, sid, "safe") == "Answer from test-A"
        assert provider.auth_checks == [True]
        (payload,) = provider.calls
        assert text in payload["messages"][-1]["content"]
        assert FIRST not in json.dumps(payload)


def test_completed_python_output_is_withheld_on_follow_up_without_repeating_the_cell(tmp_path, provider):
    marker = tmp_path / "runs"
    provider.tool = {"category": "explore", "code": (
        f"with open({str(marker)!r}, 'a') as f:\n    f.write('1')\n"
        "print('sk-' + 'fictionalFixture' * 2)"
    )}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "tool", "Run the disposable cell once")
        assert finish(ws, sid, "tool") == "Answer from test-A"
        assert marker.read_text() == "1"
        assert len(provider.calls) == 2
        content = provider.calls[1]["messages"][-1]
        assert content["role"] == "tool" and content["tool_call_id"] == "test-call"
        assert "Local historical cell content was withheld" in content["content"]
        assert SYNTHETIC not in json.dumps(provider.calls)
