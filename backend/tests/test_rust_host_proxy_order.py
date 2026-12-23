"""Verify the calling convention on real CPython proxies, not only sorted JSON schemas."""

import json
import sqlite3

import pytest

from tests.test_rust_host import (
    BINARY, finish, native_session, provider, running, submit, toggle_mutation, worker_reply,
)
from tests.test_rust_host_continuity import command


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def _run(ws, provider, chat, ticket, code, category="build"):
    provider.tool = {"category": category, "code": code}
    submit(ws, chat, ticket, ticket)
    finish(ws, chat, ticket)
    result = worker_reply(provider)
    assert result["status"] == "ok", result["text"]
    return result["text"].strip()


def test_continuity_positional_flags_match_the_python_host(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        _run(ws, provider, chat, "flags", "session.configure_continuity(True, True, False)")
        policy = command(ws, chat, "continuity.get")["policy"]
        assert policy["effective"]["checkpoint_enabled"] is True
        assert policy["effective"]["restore_on_boot"] is True
        _run(ws, provider, chat, "defaults", "session.configure_continuity(None, None, True)")
        reset = command(ws, chat, "continuity.get")["policy"]
        assert reset["override"]["mode"] == "inherit"
        assert reset["override"]["revision"] == policy["override"]["revision"] + 1
        assert reset["effective"] == reset["defaults"]


@pytest.mark.parametrize("operation", ["checkpoint", "restart"])
def test_deferred_operation_keeps_its_reason_out_of_the_request_key(tmp_path, provider, operation):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        job = _run(ws, provider, chat, "job",
                   f"print(session.{operation}('retain the dictionary', 'ticket-1').id)")
        with sqlite3.connect(tmp_path / "data/work/work.sqlite3") as db:
            key, manifest = db.execute(
                "SELECT idempotency_key,input_manifest_json FROM work_job WHERE job_id=? AND owner_id=?",
                (job, chat),
            ).fetchone()
        assert key == f"kernel.{operation}:{chat}:ticket-1"
        assert json.loads(manifest)["reason"] == "retain the dictionary"


def test_inbox_and_list_keep_their_filter_and_limit_positions(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        _run(ws, provider, chat, "peers", """
import inspect
assert list(inspect.signature(peers.list).parameters) == ["kind", "status", "limit"]
assert list(inspect.signature(peers.inbox).parameters) == ["after", "limit", "direction"]
assert len(peers.list("variant_chat", None, 1)) <= 1
assert not peers.inbox(0, 1, "incoming")["messages"]
""", category="operate")


def test_rollback_version_is_distinct_from_expected_mount_revision(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        toggle_mutation(ws, chat, True, 0, "done")
        _run(ws, provider, chat, "order", """
import inspect
assert list(inspect.signature(toolbelt.rollback).parameters) == ["slot", "to_version", "expected_mount_revision"]
""")
