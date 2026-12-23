"""Notebook controls must still target the displayed kernel and the active window."""

import json
import time

import pytest

from tests.test_rust_host import BINARY, frame, inventory, native_session, provider, running, submit, worker_reply
from tests.test_rust_host_continuity import execute
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def control(ws, chat, kind, token, **args):
    message = {"type": kind, "request_id": token, "chat_id": chat, **args}
    if kind == "chat:runtime:action":
        message["id"] = chat
    ws.send(json.dumps(message))
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        reply = json.loads(ws.recv(timeout=max(.1, deadline - time.monotonic())))
        if reply.get("request_id") == token:
            return reply
    pytest.fail("missing notebook control acknowledgement")


@pytest.mark.parametrize("kind,params", [
    ("kernel:restart", {}),
    ("kernel:restart", {"session_id": "someone-else"}),
    ("chat:runtime:action", {"action": "stop_kernel"}),
    ("chat:runtime:action", {"action": "restart_kernel"}),
])
def test_live_notebook_changes_require_the_observed_generation_and_chat(tmp_path, provider, kind, params):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        execute(ws, provider, chat, "first", "kept=41; print(kept)")
        first, = inventory(ws)
        if "session_id" in params:
            params = {**params, "generation": first["generation"]}
        reply = control(ws, chat, kind, "unconfirmed", **params)
        assert reply["type"] in {"kernel:rejected", "chat:session:error"}, reply
        after, = inventory(ws)
        assert (first["pid"], first["generation"]) == (after["pid"], after["generation"])
        assert execute(ws, provider, chat, "second", "print(kept+1)") == "42"
        result = control(ws, chat, "kernel:restart", "observed", generation=first["generation"])
        assert result["type"] == "kernel:accepted" and result["result"]["status"] == "closed"
        assert not inventory(ws)


def start_cell(tmp_path, ws, provider, chat):
    provider.tool = {"code": """
import time
from pathlib import Path
Path('entered').touch()
deadline = time.monotonic() + 20
while not Path('continue').exists() and time.monotonic() < deadline:
    time.sleep(.02)
print('continued')
"""}
    submit(ws, chat, "live", "run a cell")
    run = frame(ws, "start", session_id=chat, ticket_id="live")["run_id"]
    deadline = time.monotonic() + 10
    while not (tmp_path / "entered").is_file():
        assert time.monotonic() < deadline, "test cell did not start"
        time.sleep(.02)
    row, = inventory(ws)
    assert row["current_cell"]["run_id"] == run
    return run, row["generation"], row["current_cell"]["execution_id"]


@pytest.mark.parametrize("case", ["transferred", "stale", "missing", "unversioned", "stop-cell"])
def test_interrupt_cannot_target_a_replacement_cell_or_detached_window(tmp_path, provider, case):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        detached = case in {"transferred", "stop-cell"}
        with host.ws(pinned(chat, view_handoff=1)) as window:
            key = open_window(window, chat)
            if detached:
                moved(main, window, chat, key)
            owner = window if detached else main
            run, generation, execution = start_cell(tmp_path, owner, provider, chat)
            try:
                if case == "stop-cell":
                    response = control(main, chat, "chat:runtime:action", case, action="stop_cell")
                    assert response["type"] == "chat:session:error", response
                else:
                    args = {"execution_id": execution, "generation": generation}
                    if case == "stale":
                        args["execution_id"] = "previous"
                    if case == "missing":
                        del args["execution_id"]
                    if case == "unversioned":
                        del args["generation"]
                    response = control(main, chat, "kernel:interrupt", case, **args)
                    assert (response["type"] == "kernel:rejected"
                            or response["result"]["status"] == "stale"), response
            finally:
                (tmp_path / "continue").touch()
            frame(owner, "done", run_id=run, status="ok")
            assert worker_reply(provider)["text"].strip() == "continued"
            assert len(provider.calls) == 2


def test_cell_owner_can_interrupt_the_exact_current_execution(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        run, generation, execution = start_cell(tmp_path, ws, provider, chat)
        try:
            response = control(ws, chat, "kernel:interrupt", "current",
                               execution_id=execution, generation=generation)
            assert response["type"] == "kernel:accepted"
            assert response["result"]["execution_id"] == execution
            assert response["result"]["status"] == "requested"
            frame(ws, "done", run_id=run)
        finally:
            (tmp_path / "continue").touch()
