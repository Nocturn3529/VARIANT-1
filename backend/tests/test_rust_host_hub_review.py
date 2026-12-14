"""Exercise the native model library's local review phase without sending any HTTP requests."""

import json
import re

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, SECOND, safe, selected
from tests.test_rust_host_service_settings import change, settings


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ORIGIN = "https://huggingface.co"
SEARCH = {"operation": "search", "origin": ORIGIN, "credential": "anonymous",
          "credential_revision": "", "query": "Small Δ", "limit": 3}
FILES = {"operation": "files", "origin": ORIGIN, "credential": "anonymous",
         "credential_revision": "", "repo": "fixture/model", "revision": "main"}


def call(ws, op, rid, *, ok=True, **payload):
    ws.send(json.dumps({"type": "local-models:" + op, "request_id": rid, **payload}))
    reply = safe(frame(ws, "local-models:result", operation=op))
    assert reply["request_id"] == rid.strip()
    assert reply["ok"] is ok, reply
    if not ok:
        assert "result" not in reply and reply["error"]["code"] == "local_models_operation_failed"
        return None
    return reply["result"]


def inventory(ws, saved=False):
    snapshot = call(ws, "get", "inventory")
    assert snapshot["guarded_controls"] and set(("search", "files", "download", "cancel")) <= set(
        snapshot["supported_actions"])
    hub = snapshot["hub_review"]
    revision = hub["credential_revision"]
    assert hub == {"origin": ORIGIN, "schema": "variant1.hub.v1", "saved_key_available": saved,
                   "credential_revision": revision}
    if saved:
        assert re.fullmatch(r"[a-f0-9]{64}", revision)
    else:
        assert revision == ""
    return revision


def review(ws, action, rid="review"):
    result = call(ws, "review", rid, action=action)
    assert result["action"] == action and 1 <= result["remaining_ms"] <= 120000
    assert result["manifest"] is None and re.fullmatch("[a-f0-9]{64}", result["review_id"])
    return {"review_id": result["review_id"], "action": action, "approved": False}


def test_hub_review_is_one_shot_per_main_window_and_resets_on_navigation(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        call(ws, "review", "no-inventory", ok=False, action=SEARCH)
        inventory(ws)
        first = review(ws, SEARCH)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as pinned:
            frame(pinned, "hello")
            assert "hub_review" not in call(pinned, "get", "inventory")
            call(pinned, "review", "review", ok=False, action=SEARCH)
            call(pinned, "confirm", "decline", ok=False, **first)
        with host.ws() as other:
            native_session(other)
            inventory(other)
            call(other, "confirm", "decline", ok=False, **first)
        assert call(ws, "confirm", "decline", **first) == {
            "review_id": first["review_id"], "approved": False, "operation": "search", "output": None}
        call(ws, "confirm", "repeat", ok=False, **first)
        replacement = review(ws, FILES)
        review(ws, SEARCH)
        call(ws, "confirm", "old-review", ok=False, **replacement)
        proof = review(ws, SEARCH)
        inventory(ws)
        call(ws, "confirm", "refreshed", ok=False, **proof)
        proof = review(ws, SEARCH)
        ws.send('{"type":"chat:session:new","request_id":"switch"}')
        assert frame(ws, "chat:session")["session"]["id"] != sid
        call(ws, "confirm", "switched", ok=False, **proof)
        call(ws, "review", "no-inventory", ok=False, action=SEARCH)
        inventory(ws)
        proof = review(ws, FILES)
        call(ws, "confirm", "decline", **proof)
        assert call(ws, "get", "read")["jobs"] == []


def test_hub_review_rejects_unbound_input_and_never_accepts_partial_reviews(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        inventory(ws)
        for seq, payload in enumerate([
            {**SEARCH, "credential": "saved"}, {**SEARCH, "credential": None},
            {**SEARCH, "credential_revision": "0" * 64}, {**SEARCH, "query": "text\u202e"},
            {**SEARCH, "query": " secret "}, {**SEARCH, "query": "x" * 201},
            {**SEARCH, "origin": ORIGIN + ".invalid"}, {**SEARCH, "origin": ORIGIN + "/"},
            {**SEARCH, "limit": 0}, {**SEARCH, "limit": 51}, {**SEARCH, "token": FIRST},
            {**FILES, "repo": "fixture/../other"}, {**FILES, "revision": "moved"},
            {k: v for k, v in FILES.items() if k != "credential"},
            {**FILES, "operation": "download", "revision": "a" * 40,
             "catalog_id": "b" * 64, "paths": ["other.gguf"]},
            {"operation": "cancel", "job_id": "download_" + "0" * 32},
            {"operation": "delete", "model_id": "fixture"},
        ]):
            call(ws, "review", f"reject-{seq}", ok=False, action=payload)
        for rid in ("", " withspace", "x" * 129):
            call(ws, "review", rid, ok=False, action=SEARCH)
        for wrong in ({"action": {**SEARCH, "query": "different"}}, {"extra": True},
                      {"approved": 0}, {"review_id": "f" * 64}):
            proof = review(ws, SEARCH)
            call(ws, "confirm", "invalid", ok=False, **{**proof, **wrong})
            call(ws, "confirm", "consumed", ok=False, **proof)
        proof = review(ws, SEARCH)
        call(ws, "confirm", "review", ok=False, **proof)
        call(ws, "confirm", "consumed", ok=False, **proof)


def test_hub_review_matches_single_saved_key_authority_without_unsealing(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        inventory(ws)
        changed = change(ws, settings(ws)["models:huggingface"], FIRST)
        before = path.read_bytes()
        one = inventory(ws, True)
        saved = dict(FILES, credential="saved", credential_revision=one)
        proof = review(ws, saved)
        call(ws, "confirm", "decline", **proof)
        proof = review(ws, SEARCH)
        call(ws, "confirm", "anon-decline", **proof)
        assert path.read_bytes() == before
        change(ws, changed, SECOND)
        call(ws, "review", "stale", ok=False, action=saved)
        two = inventory(ws, True)
        assert one != two
        data = json.loads(path.read_bytes())
        [row] = data["cloud"]["credential_pools"]["service-models-huggingface"]
        [old] = json.loads(before)["cloud"]["credential_pools"]["service-models-huggingface"]
        row["secret"] = old["secret"]
        path.write_text(json.dumps(data))
        call(ws, "review", "swapped-in-place", ok=False, action={**saved, "credential_revision": two})
        assert inventory(ws, True) not in (one, two)
        for invalid in ({"enabled": False}, {"base_url": "https://other.invalid"},
                        {"expires_at": 1}, {"secret": "plain:blocked"}):
            previous = row.copy()
            row.update(invalid)
            path.write_text(json.dumps(data))
            inventory(ws)
            row.update(previous)
        data["cloud"]["credential_pools"]["service-models-huggingface"].append(dict(row, id="alternate"))
        path.write_text(json.dumps(data))
        inventory(ws)
        call(ws, "confirm", "decline", **review(ws, SEARCH))


def test_hub_review_requires_current_engine_configuration(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        inventory(ws)
        path = tmp_path / "config/llm_config.json"
        data = json.loads(path.read_bytes())
        data.setdefault("local", {})["ctx_size"] = 9876
        path.write_text(json.dumps(data))
        call(ws, "review", "stale", ok=False, action=FILES)
        stale = call(ws, "get", "stale-inventory")
        assert "hub_review" not in stale and not stale["jobs"]
