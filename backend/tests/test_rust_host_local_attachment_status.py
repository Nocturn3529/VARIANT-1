"""Existing-server diagnostics must agree with passive connection review."""

import json

import pytest

from tests.test_rust_host import BINARY, native_session, provider, running
from tests.test_rust_host_inference import ask as inspect
from tests.test_rust_host_local_attachment import Listener, MODEL, ask, configure, review

pytestmark = pytest.mark.skipif(not BINARY, reason="requires native host")


@pytest.mark.parametrize("runtime", ["mlx", "vllm", "sglang", "openai_compatible"])
def test_qualified_server_is_reviewable_not_probed_or_reported_as_a_missing_engine(tmp_path, provider, runtime):
    with Listener() as local:
        path = configure(tmp_path, local, runtime)
        initial = path.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            for name in (runtime, ""):
                row = inspect(ws, "inference:doctor", runtime_id=name)
                assert row["summary"] == "info"
                item = row["findings"][-1]
                assert item["check"] == "Existing server" and item["level"] == "info"
                assert "Existing server" in item["fix"] and "not been contacted" in item["detail"]
                assert MODEL not in json.dumps(row) and local.origin not in json.dumps(row)
            general = inspect(ws, "doctor:run", "doctor:result")
            assert any(item["title"] == "Existing server" for item in general["findings"])
            assert "No model is loaded" not in json.dumps(general)
            wrong = "mlx" if runtime != "mlx" else "vllm"
            assert inspect(ws, "inference:doctor", runtime_id=wrong)["summary"] == "warn"
            review(ws, chat, local, runtime)
        assert path.read_bytes() == initial
        local.idle()
        assert not provider.calls


@pytest.mark.parametrize("code,field,value", [
    ("runtime_not_selected", "runtime", "llamacpp"),
    ("local_mode_required", "enabled", False),
    ("model_required", "model", "team/../private-for-test"),
    ("context_size_invalid", "context_size", 2047),
    ("endpoint_invalid", "endpoint", "http://127.0.0.1:7654/v1?private-for-test"),
    ("anonymous_only", "api_key_env", "private-for-test"),
    ("unsupported_settings", "extra", "private-for-test"),
    ("unsupported_settings", "support", False),
])
def test_unavailable_review_reports_only_a_fixed_reason_and_uses_the_same_checks(tmp_path, provider, code, field, value):
    with Listener() as local:
        path = configure(tmp_path, local, supported=field != "support")
        data = json.loads(path.read_bytes())
        if field == "enabled":
            data["local"][field] = value
        elif field == "runtime":
            data["inference"][field] = value
        elif field != "support":
            data["inference"]["runtimes"]["mlx"][field] = value
        path.write_text(json.dumps(data))
        initial = path.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            state = ask(ws, chat)
            assert not state["available"] and not state["attached"] and "review" not in state
            assert state.get("unavailable_reason") == code
            report = inspect(ws, "inference:doctor", runtime_id="mlx")
            assert report["summary"] == "warn"
            item = report["findings"][-1]
            assert item["check"] == "Existing server" and item["fix"]
            for reply in (state, report):
                assert "private-for-test" not in json.dumps(reply) and local.origin not in json.dumps(reply)
        assert path.read_bytes() == initial
        local.idle()
        assert not provider.calls
