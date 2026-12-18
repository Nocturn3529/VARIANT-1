"""Closing the primary window checks the whole host without inspecting private content."""

import json
import sqlite3
import sys
from contextlib import closing
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, automation_result, execution, frame, native_session, provider, running, submit
from tests.test_rust_host_input import fence, queue, send
from tests.test_rust_host_kernel_controls import start_cell
from tests.test_rust_host_terminal_resize import opened
from tests.test_rust_host_webhooks import create
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
COMMAND = "desktop:exit:activity"
COUNTS = {"active_chats", "queued_inputs", "active_jobs", "terminals", "processes",
          "busy_kernels", "idle_kernels", "messaging_active"}


def expect(ws, *, refused=False, data=None, bad_id=None, **counts):
    request = str(uuid4()) if bad_id is None else bad_id
    ws.send(json.dumps({"type": COMMAND, "request_id": request, **(data or {})}))
    common = {"type": COMMAND + ":result", "request_id": request if bad_id is None else ""}
    reply = frame(ws, common["type"], request_id=common["request_id"])
    if refused:
        assert reply == {**common, "ok": False}
        return
    assert reply == {**common, "ok": True, **dict.fromkeys(COUNTS, 0), **counts}
    assert all(type(reply[field]) is int for field in COUNTS)


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_only_exact_main_reads_return_counts_without_changing_a_cold_kernel(tmp_path, mode):
    ledger = tmp_path / "data/astb/kernel-cells.sqlite3"
    with running(tmp_path, mode=mode) as host, host.ws() as main:
        hello = frame(main, "hello")
        assert hello["exit_activity"] is True
        with closing(sqlite3.connect(ledger.as_uri() + "?mode=ro", uri=True)) as observer:
            version = observer.execute("PRAGMA data_version").fetchone()
            expect(main)
            for bad in ("", "Efbacd09-bdc1-405a-81ab-2533a468d16b", " " + str(uuid4()), str(uuid4()).replace("-", "")):
                expect(main, refused=True, bad_id=bad)
            expect(main, refused=True, data={"chat_id": "extra"})
            expect(main)
            assert observer.execute("PRAGMA data_version").fetchone() == version
            assert not observer.execute(
                "SELECT 1 FROM sqlite_master WHERE name='kernel_capsule_authority'"
            ).fetchone()


def test_detached_run_and_parked_input_remain_visible_from_main(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        with host.ws(pinned(chat)) as view:
            assert frame(view, "hello")["exit_activity"] is False
            expect(view, refused=True)
        with host.ws(pinned(chat, view_handoff=1)) as child:
            token = open_window(child, chat)
            moved(main, child, chat, token)
            expect(child, refused=True)
            submit(child, chat, "root", "hold")
            start = frame(child, "start", ticket_id="root")
            try:
                assert provider.hold.wait(4)
                queue(child, chat, start, "private-later", "follow_up")
                expect(main, active_chats=1, queued_inputs=1)
                send(child, chat, "cancel", "stop", **fence(start))
                frame(child, "cancelling", accepted=True)
                frame(child, "run:settled", status="cancelled")
            finally:
                provider.release.set()
            send(child, chat, "chat:queue:get", "verify")
            snapshot = frame(child, "chat:queue_snapshot", request_id="verify")
            assert [i["state"] for i in snapshot["items"]] == ["parked"]
            expect(main, queued_inputs=1)
            assert len(provider.calls) == 1
            moved(main, child, chat, token, "return", "returned")


def test_terminal_and_process_registration_are_counted_separately(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        opened(main, chat, tmp_path, pipes=True)
        expect(main, terminals=1)
        execution(main, chat, "process:start", command=[
            sys.executable, "-I", "-B", "-S", "-c", "import time; time.sleep(45)",
        ])
        expect(main, terminals=1, processes=1)


def test_busy_and_idle_kernel_counts_have_no_code_or_identity(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        run, _, _ = start_cell(tmp_path, main, provider, chat)
        try:
            expect(main, active_chats=1, busy_kernels=1)
        finally:
            (tmp_path / "continue").touch()
        frame(main, "done", run_id=run, status="ok")
        frame(main, "run:settled", run_id=run)
        expect(main, idle_kernels=1)


def test_observation_counts_active_work_without_cancelling_it(tmp_path, provider):
    def held(_):
        provider.hold.set()
        provider.release.wait(15)

    provider.tool = held
    with running(tmp_path, mode="native") as host, host.ws() as main:
        native_session(main)
        task = create(main)
        main.send(json.dumps({"type": "automation:run", "id": task["id"], "request_id": "one"}))
        job = frame(main, "automation:accepted", action="run")["job_id"]
        try:
            assert provider.hold.wait(8)
            expect(main, active_jobs=1)
        finally:
            provider.release.set()
        assert automation_result(main, task["id"], job)["status"] == "ok"
        assert len(provider.calls) == 1
