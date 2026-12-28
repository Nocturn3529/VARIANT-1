"""Run the desktop example through a loopback provider and a real Python worker."""

import json

import pytest

from tests import REPO_ROOT
from tests.chat.test_media import request, saved
from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, worker_reply


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SAMPLE = (REPO_ROOT / "rust/desktop/src/ui/settings/refunds.csv").read_text(encoding="utf-8").strip()
QUESTION = "Which orders were refunded twice? Keep the table for my next question."
REVISION = "Exclude December and compare both results."


def test_revise_the_same_refunds_table_and_reopen_without_replaying(tmp_path, provider):
    attachment = {"inline_only": True, "kind": "text", "name": "refunds.csv", "text": SAMPLE}
    provider.tool = {"code": f"""
import csv, io, json
refunds = list(csv.DictReader(io.StringIO({SAMPLE!r})))
def duplicates(rows):
    amounts = {{}}
    for row in rows:
        amounts.setdefault(row['order_id'], []).append(int(row['amount']))
    return {{k: [len(v), sum(v)] for k, v in amounts.items() if len(v) == 2}}
original = duplicates(refunds)
print(json.dumps(original))
"""}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            request(ws, chat, "first", QUESTION, attachments=[attachment])
            finish(ws, chat, "first")
            assert SAMPLE in provider.calls[0]["messages"][-1]["content"]
            original = {"A17": [2, 48], "B42": [2, 22]}
            reply = worker_reply(provider)
            assert reply["status"] == "ok"
            assert json.loads(reply["text"]) == original

        # A new socket must keep this chat's live Python generation. The second
        # cell has no data literal and receives no second attachment.
        provider.tool = {"code": """
revised = duplicates(row for row in refunds if row['date'][5:7] != '12')
print(json.dumps([original, revised]))
"""}
        with host.ws() as ws:
            assert native_session(ws) == chat
            request(ws, chat, "revision", REVISION)
            finish(ws, chat, "revision")
            reply = worker_reply(provider)
            assert reply["status"] == "ok"
            assert json.loads(reply["text"]) == [original, {"A17": [2, 48]}]
            assert SAMPLE not in provider.calls[-2]["messages"][-1]["content"]
            host.shutdown()

    # Reopening the saved conversation is a read, even if the last receipt
    # was lost. It does not require restoring a live worker.
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        history = saved(ws, chat)
        assert [item["text"] for item in history if item["role"] == "user"] == [QUESTION, REVISION]
        request(ws, chat, "revision", REVISION)
        assert frame(ws, "chat:execution", ticket_id="revision")["submission"]["status"] == "settled"
        assert saved(ws, chat) == history
        assert len(provider.calls) == 4
        host.shutdown()
