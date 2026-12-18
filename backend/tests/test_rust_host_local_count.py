"""Use only the private llama-server simulator for local prompt accounting."""

import json
import time

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running, submit
from tests.test_rust_host_inline_attachments import IMAGE
from tests.test_rust_host_local import configure, local, simulator
from tests.test_rust_host_media import request
from tests.test_rust_host_usage import query


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
PRIVATE = "synthetic local text Ω"
TEMPLATE = ("messages", "tools", "tool_choice", "reasoning_budget", "chat_template_kwargs")


def context(ws, sid):
    ws.send(json.dumps({"type": "chat:context", "id": sid, "request_id": "scope"}))
    return frame(ws, "chat:context", session_id=sid, request_id="scope")


def configure_case(tmp_path, simulator, case):
    directory, _, config = configure(tmp_path, simulator)
    document = json.loads(config.read_bytes())
    document["local"]["reasoning_budget"] = 0
    config.write_text(json.dumps(document))
    (directory / "counter.case").write_text(case)
    return directory


def complete(ws, chat, text=PRIVATE):
    submit(ws, chat, "size", text)
    start = frame(ws, "start", ticket_id="size")
    done = frame(ws, "done", run_id=start["run_id"], durable=True)
    frame(ws, "run:settled", run_id=start["run_id"])
    return done


def calls(directory):
    return (directory / "counter.calls").read_text().splitlines()


def generation_files(directory):
    return list(directory.glob("[0-9]*.request"))


def test_count_of_the_prepared_local_prompt_can_fit_even_when_the_estimate_is_too_large(tmp_path, simulator):
    directory = configure_case(tmp_path, simulator, "exact")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert context(ws, chat)["status"] == "empty"
        assert not (directory / "starts").exists() and not (directory / "counter.calls").exists()
        done = complete(ws, chat, PRIVATE * 1300)
        assert done["status"] == "ok" and done["text"] == "local reply", done
        assert done["receipt"]["provider_attempts"] == 1
        request, = generation_files(directory)
        generated = json.loads(request.read_bytes())
        counted = json.loads((directory / "native.request").read_bytes())
        assert counted == {key: generated[key] for key in TEMPLATE}
        assert counted["chat_template_kwargs"] == {"enable_thinking": False}
        assert counted["reasoning_budget"] == 0 and counted["tool_choice"] == "auto"
        assert len(counted["tools"]) == 1 and PRIVATE in counted["messages"][-1]["content"]
        assert generated["max_tokens"] == 4608
        row, = query(ws, session_id=chat)["items"]
        assert row["budget"]["estimator"] == "exact" and PRIVATE not in json.dumps(row)
        assert row["budget"]["estimated_input_tokens_lower_bound"] == 4352
        for _ in range(2):
            live = context(ws, chat)
            assert live["used_tokens"] == 4352 and live["measurement"] == "llama_input_tokens"
            assert live["context_limit_tokens"] == 9216 and live["output_reserve_tokens"] == 4608
        assert calls(directory) == ["native"]
        assert not (directory / "unexpected-headers").exists()


@pytest.mark.parametrize("case", ["oversize", "legacy-oversize"])
def test_reject_even_a_short_prompt_when_the_engine_counts_over_the_budget(tmp_path, simulator, case):
    directory = configure_case(tmp_path, simulator, case)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        done = complete(ws, chat)
        assert done["status"] == "error" and "4353 input tokens" in done["text"]
        assert ("approximately" in done["text"]) == case.startswith("legacy")
        assert done["receipt"]["provider_attempts"] == 0 and not generation_files(directory)
        assert query(ws, session_id=chat)["items"] == []
        assert calls(directory) == (["native"] if case == "oversize" else ["native", "template", "tokens"])


@pytest.mark.parametrize("case", ["legacy", "flat"])
def test_legacy_local_template_uses_only_the_scoped_text_and_preserves_estimate_labels(tmp_path, simulator, case):
    directory = configure_case(tmp_path, simulator, case)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        done = complete(ws, chat)
        assert done["status"] == "ok" and done["receipt"]["provider_attempts"] == 1
        assert calls(directory) == ["native", "template", "tokens"]
        assert (directory / "native.request").read_bytes() == (directory / "template.request").read_bytes()
        payload = json.loads((directory / "tokens.request").read_bytes())
        if case == "legacy":
            assert payload == {"content": "rendered locally Ω"}
        else:
            assert PRIVATE in payload["content"] and "ipython" in payload["content"]
        sample = context(ws, chat)
        assert 4300 <= sample["used_tokens"] <= 4352
        assert sample["measurement"].startswith("estimated")
        assert len(generation_files(directory)) == 1


@pytest.mark.parametrize("case", ["invalid", "duplicate", "redirect"])
def test_an_invalid_count_never_waives_the_existing_limit_or_triggers_a_redirect(tmp_path, simulator, case):
    directory = configure_case(tmp_path, simulator, case)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        done = complete(ws, chat, PRIVATE * 1300)
        assert done["status"] == "error" and "approximately" in done["text"], done
        assert done["receipt"]["provider_attempts"] == 0 and not generation_files(directory)
        assert local(ws, "get", "server")["runtime"]["ready"]
        assert calls(directory) == ["native"] and not (directory / "unexpected-headers").exists()


@pytest.mark.parametrize("interruption", ["cancel", "model-replaced"])
def test_interrupted_size_check_cannot_submit_a_model_request(tmp_path, simulator, interruption):
    directory = configure_case(tmp_path, simulator, "hold")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "check", PRIVATE)
        start = frame(ws, "start", ticket_id="check")
        try:
            end = time.monotonic() + 5
            while not (directory / "native.request").exists() and time.monotonic() < end:
                time.sleep(0.02)
            assert (directory / "native.request").exists()
            if interruption == "cancel":
                ws.send(json.dumps({"type": "cancel", "session_id": chat, "run_id": start["run_id"],
                                    "admission_id": start["admission_id"]}))
            else:
                (tmp_path / "models/user/first.gguf").write_bytes(b"different weights")
                (directory / "counter.release").touch()
            done = frame(ws, "done", run_id=start["run_id"])
            assert done["status"] == ("cancelled" if interruption == "cancel" else "error")
            assert done["receipt"]["provider_attempts"] == 0
        finally:
            (directory / "counter.release").touch()
        frame(ws, "run:settled", run_id=start["run_id"])
        assert calls(directory) == ["native"] and not generation_files(directory)
        assert query(ws, session_id=chat)["items"] == []


@pytest.mark.parametrize("case", ["exact", "legacy"])
def test_images_are_counted_by_the_native_endpoint_only(tmp_path, simulator, case):
    directory = configure_case(tmp_path, simulator, case)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, sid, "image", attachments=[IMAGE])
        done = frame(ws, "done", ticket_id="image")
        frame(ws, "run:settled", run_id=done["run_id"])
        assert calls(directory) == ["native"]
        native = json.loads((directory / "native.request").read_bytes())
        assert "data:image/png;base64," in json.dumps(native["messages"])
        assert "data:image" not in json.dumps(query(ws, session_id=sid))
        if case == "exact":
            assert done["status"] == "ok"
            generated, = generation_files(directory)
            assert native["messages"] == json.loads(generated.read_bytes())["messages"]
        else:
            # The text-only endpoints cannot measure the media in this input.
            assert not (directory / "tokens.request").exists()


def test_reported_usage_wins_over_the_pre_generation_count(tmp_path, simulator):
    directory = configure_case(tmp_path, simulator, "exact")
    (directory / "gateway.case").write_text("reported")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        done = complete(ws, sid)
        assert done["status"] == "ok"
        measured = context(ws, sid)
        assert measured["measurement"] == "provider_reported" and measured["used_tokens"] == 15
        row, = query(ws, session_id=sid)["items"]
        assert row["budget"]["estimated_input_tokens_lower_bound"] == 4352
        assert row["usage"]["input_tokens"] == 15 and row["usage"]["total_tokens"] == 20
        assert calls(directory) == ["native"]
