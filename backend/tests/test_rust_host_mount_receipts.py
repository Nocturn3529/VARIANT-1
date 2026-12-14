"""Category receipts delivered to a loopback model by the native CPython host."""

import json

import pytest

from tests.test_rust_host import (
    BINARY, frame, inventory, native_session, provider, running, submit, toggle_mutation, worker_reply,
)
from tests.test_rust_host_catalog_controls import catalog

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def invoke(ws, provider, chat, ticket, *, status="ok", **args):
    provider.tool = args
    before = len(provider.calls)
    submit(ws, chat, ticket, "Ω")
    start = frame(ws, "start", session_id=chat, ticket_id=ticket)
    call = frame(ws, "activity", event="tool:start", tool="ipython", run_id=start["run_id"])
    event = frame(ws, "activity", event="tool:result", call_id=call["call_id"])
    done = frame(ws, "done", status="ok", durable=True, run_id=start["run_id"])
    frame(ws, "run:settled", run_id=start["run_id"])
    assert len(provider.calls) == before + 2
    assert (done["receipt"]["tool_calls"], done["receipt"]["llm_calls"]) == (1, 2)
    reply = worker_reply(provider)
    assert event["status"] == status, reply
    assert reply["chat_id"] == chat
    if "code" in args:
        assert reply["schema"] == "variant1.kernel-execution.v1"
        assert reply["execution_id"] == call["call_id"] and reply["status"] == status
        assert reply["kernel_generation"] > 0
        assert {"ledger", "namespace_delta", "runtime_profile", "mount_card", "mutation"}.isdisjoint(reply)
    return reply


def assert_selection(receipt, chat, state, category, *, unchanged=False):
    fields = {
        "schema", "chat_id", "catalog_release_id", "category_id", "mount_revision", "unchanged", "guidance",
    }
    assert receipt["schema"] == "variant1.astb.mount-selection.v1"
    assert receipt["chat_id"] == chat
    assert receipt["catalog_release_id"] == state["catalog_release_id"]
    assert receipt["category_id"] == state["selected_category_id"] == category
    assert receipt["mount_revision"] == state["mount_revision"] > 0
    assert receipt["unchanged"] is unchanged
    assert isinstance(receipt["guidance"], str) and receipt["guidance"].strip()
    if unchanged:
        assert set(receipt) == fields
        assert "already mounted" in receipt["guidance"].lower()
        assert state["mount_card"] not in receipt["guidance"]
    else:
        assert set(receipt) == fields | {"mount_card", "mutation"}
        assert receipt["mount_card"] == state["mount_card"]
        assert f"{category.title()} mounted" in receipt["mount_card"]
        assert "Python calls below" in receipt["mount_card"]
        authority = receipt["mutation"]["authority"]
        assert set(receipt["mutation"]) == {"authority"}
        assert set(authority) == {"effective_write_enabled"}
        assert authority["effective_write_enabled"] is state["mutation_effective_enabled"]


def history(ws, chat, request):
    ws.send(json.dumps({"type": "kernel:history", "request_id": request, "chat_id": chat}))
    return frame(ws, "kernel:history", request_id=request)["items"]


def test_category_only_discloses_one_card_and_never_starts_a_kernel(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        first = invoke(ws, provider, chat, "one", category="build")
        mounted = catalog(ws)
        assert_selection(first, chat, mounted, "build")
        assert not mounted["mutation_effective_enabled"]
        assert "tools.read_file(" in first["mount_card"]
        assert not inventory(ws)
        repeated = invoke(ws, provider, chat, "two", category="build")
        after = catalog(ws)
        assert_selection(repeated, chat, after, "build", unchanged=True)
        assert repeated["mount_revision"] == first["mount_revision"]
        assert after["mount_history"] == mounted["mount_history"]
        assert not inventory(ws) and not history(ws, chat, "no-cells")


def test_failed_cell_discloses_changed_mount_once_and_retains_python_effects(tmp_path, provider):
    (tmp_path / "sample.txt").write_text("ready", encoding="utf-8")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        toggle_mutation(ws, chat, True, 0, "done")
        initial = invoke(ws, provider, chat, "one", category="explore", code="values = [70]\nprint('seed')")
        prior = catalog(ws)
        assert_selection(initial["mount"], chat, prior, "explore")
        assert prior["mutation_effective_enabled"] is True
        assert initial["text"].strip() == "seed"

        failure = invoke(ws, provider, chat, "two", category="build", status="error",
                         code="values.append(3)\nraise ValueError('failed-after-mount')")
        changed = catalog(ws)
        assert_selection(failure["mount"], chat, changed, "build")
        assert "tools.read_file(" in failure["mount"]["mount_card"]
        assert failure["error"]["code"] == "python_exception"
        assert "failed-after-mount" in failure["text"] and "Build mounted" not in failure["text"]
        assert changed["mount_revision"] == prior["mount_revision"] + 1
        assert [entry["category_id"] for entry in changed["mount_history"]] == ["explore", "build"]
        same = invoke(ws, provider, chat, "three", category="build", code="print(sum(values))")
        assert "mount" not in same and same["text"].strip() == "73"
        continued = invoke(ws, provider, chat, "four", code="print(values, tools.read_file(path='sample.txt', offset=1, limit=1).text)")
        assert "mount" not in continued and continued["text"].strip() == "[70, 3] ready"
        final = catalog(ws)
        assert final["selected_category_id"] == "build"
        assert final["mount_revision"] == changed["mount_revision"]
        assert final["mount_history"] == changed["mount_history"]
        worker, = inventory(ws)
        replies = [initial, failure, same, continued]
        assert all(row["kernel_generation"] == worker["generation"] for row in replies)
        cells = history(ws, chat, "all")
        assert [(row["execution_id"], row["status"]) for row in cells] == [
            (reply["execution_id"], reply["status"]) for reply in replies
        ]
        assert cells[1]["error_code"] == "python_exception"
