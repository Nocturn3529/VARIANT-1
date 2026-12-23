"""An unavailable sign-in operation returns a correlated answer without account changes."""

import json

import pytest

from tests.host.test_host import BINARY, frame, native_session, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_unsupported_account_operations_are_correlated_and_passive(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        config = tmp_path / "config/llm_config.json"
        prior = config.read_bytes()
        provider = "unsupported-fixture"
        for operation, expected in (("start", "error"), ("cancel", "cancelled"),
                                    ("disconnect", "disconnect:error")):
            request = f"account-{operation}"
            ws.send(json.dumps({"type": f"cloud:oauth:{operation}", "provider": provider,
                                "request_id": request, "code": "private-marker"}))
            result = frame(ws, f"cloud:oauth:{expected}", request_id=request)
            assert result["provider"] == provider
            assert "private-marker" not in json.dumps(result)
            if operation == "cancel":
                assert result["cancelled"] is False
            else:
                assert result["error"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            detached.send(json.dumps({"type": "cloud:oauth:start", "provider": provider,
                                      "request_id": "detached"}))
            assert frame(detached, "error", request_id="detached")["error"] == "main_deck_required"
        assert config.read_bytes() == prior
