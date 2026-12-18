"""Current-chat evidence browsing through the native desktop protocol."""

import json
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SCHEMA = "variant1.session-context-result.v1"


def request(ws, chat, op, *, ok=True, **args):
    ticket = str(uuid4())
    ws.send(json.dumps({"type": "external-context:request", "request_id": ticket,
                        "chat_id": chat, "operation": op, **args}))
    reply = frame(ws, "external-context:result", chat_id=chat, operation=op, request_id=ticket, ok=ok)
    if not ok:
        assert "result" not in reply and reply["error"]["code"] == "context_request_invalid"
        return None
    result = reply["result"]
    if op in ("capture", "refresh"):
        assert result["status"]["schema"] == SCHEMA
        assert result["view_id"] == result["status"]["view_id"]
    else:
        assert result["schema"] == SCHEMA
    return result


def test_copied_profile_evidence_is_scoped_paged_and_explicit(tmp_path, provider):
    body = "Evidence Δ 🦉 Καλημέρα e\u0301 " * 14
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "first", body.strip())
        finish(ws, chat, "first")
        host.shutdown()

    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        assert native_session(ws) == chat
        assert not request(ws, chat, "views")["items"]
        view = request(ws, chat, "capture")
        key = view["view_id"]
        assert view["status"]["counts"]["message"] == 2
        assert request(ws, chat, "status", view_id=key)["counts"] == view["status"]["counts"]
        pages = []
        for start in range(2):
            page = request(ws, chat, "read", view_id=key, kind="message", limit=1, after=start)
            assert page["view_id"] == key and page["has_more"] == (start == 0)
            assert page["next_cursor"] == (1 if start == 0 else None)
            row, = page["items"]
            assert row["source_chat_id"] == chat and row["ordinal"] == start
            assert row["kind"] == "message" and len(row["preview"]) <= 600
            pages.append(row)
        result = request(ws, chat, "search", view_id=key, kind="message", query="καλημέρα")
        hit, = result["items"]
        assert result["view_id"] == key and not result["has_more"]
        assert hit["source_chat_id"] == chat and hit["source_id"] == pages[0]["source_id"]
        assert "Καλημέρα" in hit["snippet"]
        chunks = []
        offset = 0
        for _ in range(100):
            piece = request(ws, chat, "expand", view_id=key, source_id=hit["source_id"],
                            offset=offset, max_chars=37, part="result")
            assert piece["view_id"] == key and piece["offset"] == offset
            assert piece["source"]["source_chat_id"] == chat
            assert piece["source"]["source_id"] == hit["source_id"]
            assert piece["offset_unit"] == "Unicode characters" and len(piece["text"]) <= 37
            chunks.append(piece["text"])
            offset += len(piece["text"])
            if not piece["has_more"]:
                assert piece["next_offset"] is None and offset == piece["total_chars"]
                break
            assert piece["next_offset"] == offset
        else:
            pytest.fail("expansion cursor did not finish")
        assert body.strip() in "".join(chunks)
        for op, invalid in [("read", {"limit": 201}), ("search", {"query": " "}),
                            ("expand", {"source_id": pages[0]["source_id"], "offset": -1})]:
            request(ws, chat, op, ok=False, view_id=key, **invalid)
        views = request(ws, chat, "views")
        assert [item["view_id"] for item in views["items"]] == [key]
        assert (views["items"][0]["source_chat_id"], views["items"][0]["child_id"]) == (chat, "")
        newer = request(ws, chat, "refresh", view_id=key)["view_id"]
        assert newer != key
        host.shutdown()

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        latest = request(ws, chat, "views", limit=1)
        assert latest["has_more"] and latest["items"][0]["view_id"] == newer
        older = request(ws, chat, "views", limit=1, after=latest["next_cursor"])
        assert not older["has_more"] and older["items"][0]["view_id"] == key
        assert request(ws, chat, "views")["items"] == latest["items"] + older["items"]
        assert len(provider.calls) == 1
        host.shutdown()


def test_context_panel_reads_retained_cell_parts_without_booting_a_kernel(tmp_path, provider):
    provider.tool = {"category": "operate", "code": "print('recorded result Ω')"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "record", "Run one cell")
        finish(ws, chat, "record")
        count = len(provider.calls)
        host.shutdown()

    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        assert native_session(ws) == chat
        view = request(ws, chat, "capture")
        assert view["status"]["counts"]["cell"] == 1
        key = view["view_id"]
        page = request(ws, chat, "search", view_id=key, kind="cell", query="recorded result")
        row, = page["items"]
        assert row["kind"] == "cell" and row["source_chat_id"] == chat
        assert "recorded result" in row["snippet"] and page["cell_search_incomplete_count"] == 0
        args = {"view_id": key, "source_id": row["source_id"], "offset": 0, "max_chars": 12000}
        source = request(ws, chat, "expand", part="source", **args)
        assert source["text"].strip() == provider.tool["code"]
        result = request(ws, chat, "expand", part="text", **args)
        assert "recorded result Ω" in result["text"]
        assert source["source"] == result["source"]
        assert source["source"]["source_chat_id"] == chat and source["source"]["kind"] == "cell"
        request(ws, chat, "expand", part="unknown", ok=False, **args)
        ws.send('{"type":"kernel:inventory:get","request_id":"verify"}')
        inventory = frame(ws, "kernel:inventory:result", request_id="verify")
        assert not any(item.get("pid") for item in inventory["items"])
        assert len(provider.calls) == count
        host.shutdown()
