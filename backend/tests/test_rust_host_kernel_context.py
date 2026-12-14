"""Transient notebook evidence on the native host's loopback model requests."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, inventory, native_session, provider, running, submit
from tests.test_rust_host_continuity import execute, new_chat
from tests.test_rust_host_model_switch import chats, seed, switch
from tests.test_rust_host_usage import wire

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
HEADER = "## Python notebook\n"
SEED = "private_variable_82 = 'private_value_93'\nprint('private_output_74')"


def ask(ws, provider, chat, ticket):
    provider.tool = None
    before = len(provider.calls)
    submit(ws, chat, ticket, "Continue.")
    finish(ws, chat, ticket)
    assert len(provider.calls) == before + 1
    messages = provider.calls[-1]["messages"]
    assert messages[-1]["role"] == "user"
    assert HEADER.strip() not in json.dumps(messages[:-1])
    content = messages[-1]["content"]
    assert content.startswith("Continue.\n\n---\n")
    assert content.endswith("</variant1_current_context>")
    if HEADER not in content:
        return ""
    assert content.count(HEADER) == 1
    prefix, text = content.split(HEADER)
    assert "<variant1_current_context>" in prefix
    note = text.split("\n\n", 1)[0]
    assert 0 < len(note.encode()) <= 256
    assert not any(name in content for name in (
        "private_variable_82", "private_value_93", "private_output_74", "private_failure_65",
    ))
    return note


def test_notebook_context_is_live_only_for_the_current_turn_and_cold_after_restart(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert not ask(ws, provider, chat, "empty")
        assert not inventory(ws)
        system = provider.calls[-1]["messages"][0]
        assert execute(ws, provider, chat, "seed", SEED) == "private_output_74"
        worker, = inventory(ws)
        generation = worker["generation"]
        note = ask(ws, provider, chat, "warm")
        assert note == f"CPython generation {generation} was live at turn start. Last recorded cell #1 succeeded."
        assert provider.calls[-1]["messages"][0] == system
        assert inventory(ws)[0]["pid"] == worker["pid"]
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        assert "## Python notebook" not in json.dumps(frame(ws, "chat:session")["session"])
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        assert not inventory(ws)
        note = ask(ws, provider, chat, "cold")
        assert note == f"No live CPython worker at turn start. Last recorded cell #1 (generation {generation}) succeeded."
        assert provider.calls[-1]["messages"][0] == system
        assert not inventory(ws)


def bind(ws, chat, directory, request):
    ws.send(json.dumps({"type": "chat:project:set", "request_id": request, "chat_id": chat,
                        "root": str(directory)}))
    return frame(ws, "chat:project:result", request_id=request, chat_id=chat, ok=True)["project_revision"]


def test_notebook_context_stops_at_chat_workspace_and_revision_boundaries(tmp_path, provider):
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        owner = native_session(ws)
        revision = bind(ws, owner, first, "initial")
        execute(ws, provider, owner, "seed", SEED)
        assert ask(ws, provider, owner, "original")
        sibling = new_chat(ws)
        assert bind(ws, sibling, first, "same") == revision
        assert not ask(ws, provider, sibling, "other-chat")
        worker, = inventory(ws)
        assert worker["chat_id"] == owner
        ws.send(json.dumps({"type": "chat:session:get", "id": owner}))
        assert frame(ws, "chat:session")["session"]["id"] == owner
        assert bind(ws, owner, second, "move") > revision
        assert not ask(ws, provider, owner, "moved")
        assert bind(ws, owner, first, "back") > revision
        assert not ask(ws, provider, owner, "returned")
        assert not inventory(ws)


def test_uncertain_cell_takes_priority_over_more_recent_errors_without_replaying(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        provider.tool = {"code": "import os\nos._exit(17)"}
        submit(ws, chat, "lost", "lost")
        frame(ws, "done", status="error", durable=True)
        frame(ws, "run:settled")
        assert len(provider.calls) == 1
        assert "has unconfirmed effects" in ask(ws, provider, chat, "after-loss")
        assert not inventory(ws)
        provider.tool = {"code": "raise ValueError('private_failure_65')"}
        submit(ws, chat, "failed", "failed")
        finish(ws, chat, "failed")
        note = ask(ws, provider, chat, "after-failure")
        assert "Last recorded cell #2 returned an error" in note
        assert "Earlier cell #1" in note and "has unconfirmed effects" in note
        execute(ws, provider, chat, "ok", "print('ok')")
        note = ask(ws, provider, chat, "after-success")
        assert "Last recorded cell #3 succeeded" in note
        assert "Earlier cell #1" in note and "has unconfirmed effects" in note
        assert "#2" not in note
        ws.send(json.dumps({"type": "kernel:history", "request_id": "history", "chat_id": chat}))
        rows = frame(ws, "kernel:history", request_id="history")["items"]
        assert [row["status"] for row in rows] == ["unknown_effect", "error", "ok"]


def test_compaction_retains_the_summary_and_adds_only_current_notebook_evidence(tmp_path, provider, wire, chats):
    path = tmp_path / "config/llm_config.json"
    config = json.loads(path.read_bytes())
    config["cloud"]["custom_endpoints"][-1]["context_length"] = 12288
    path.write_text(json.dumps(config))
    chat, _ = seed(chats)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        assert switch(ws, chat, "compress")["context_compacted"]
        assert len(wire.requests) == 1
        assert "## Python notebook" not in json.dumps(wire.requests)
        execute(ws, provider, chat, "done", "print('ok')")
        assert "Last recorded cell #1 succeeded" in ask(ws, provider, chat, "continue")
        request = provider.calls[-1]
        assert "Verified Ω" in json.dumps(request["messages"][1:-1], ensure_ascii=False)
        assert len(wire.requests) == 1
