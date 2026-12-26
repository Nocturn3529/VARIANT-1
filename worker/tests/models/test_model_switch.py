"""Session switches use the current model for a single, private recap."""

import json
import time

import pytest

from tests.conversation_fixture import open_sessions
from tests.host.test_host import (
    BINARY, ROOT, finish, frame, native_session, provider, running, runtime_status, submit, worker_reply,
)
from tests.host.test_egress import SYNTHETIC
from tests.host.test_usage import HIDDEN, query, wire

COMPACT_SUMMARY_SENTINEL = "<variant1-recap-complete/>"
COMPACT_SUMMARY_SECTIONS = (
    "Goal",
    "Confirmed Results",
    "Pending Work",
    "Failed Attempts (not blockers)",
    "Exact Context",
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
CURRENT = {"mode": "cloud", "provider": "custom-fixture", "model": "test-B"}
TARGET = {"mode": "cloud", "provider": "custom-small", "model": "test-C"}
SUMMARY = "\n".join([f"## {section}\nVerified Ω." for section in COMPACT_SUMMARY_SECTIONS]
                    + [COMPACT_SUMMARY_SENTINEL])


def events(text=SUMMARY, stop="stop"):
    return [
        {"choices": [{"index": 0, "delta": {"role": "assistant", "content": text}}]},
        {"choices": [{"index": 0, "delta": {}, "finish_reason": stop}]},
        {"choices": [], "usage": {"prompt_tokens": 71, "completion_tokens": 12, "total_tokens": 83}},
    ]


def delayed(wire):
    first, *rest = events()
    yield first
    wire.partial.set()
    wire.resume.wait(10)
    yield from rest


@pytest.fixture
def chats(tmp_path, provider, wire):
    path = tmp_path / "config/llm_config.json"
    cfg = json.loads(path.read_bytes())
    cfg["cloud"]["custom_endpoints"].append({
        "id": TARGET["provider"], "name": "Small", "model": TARGET["model"], "models": [TARGET["model"]],
        "base_url": provider.origin + "/v1", "context_length": 8192, "discover_models": False,
    })
    cfg["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": TARGET["provider"], "adapter": "openai.*",
        "model": TARGET["model"], "status": "developer",
    })
    path.write_text(json.dumps(cfg))
    wire.events = events()
    return open_sessions(tmp_path / "data/conversations")


def seed(chats, count=14, large=True, marker=""):
    sid = chats.create_session()
    assert chats.set_model_route(sid, CURRENT)
    for i in range(count):
        reply = f"Answer {i:02d} ✓"
        if marker and i == 0:
            reply += " " + marker
        if large and i < 6:
            reply += " earlier assistant evidence" * 160
        chats.append_messages(sid, [
            {"role": "user", "text": f"Question {i:02d} 東京"},
            {"role": "assistant", "text": reply},
        ])
    return sid, chats.canonical_context(sid)


def switch(ws, sid, request, *, wait=True, route=TARGET):
    ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": sid, "request_id": request, **route}))
    if wait:
        return frame(ws, "session:settings:ack", operation="mode:set", request_id=request, session_id=sid)


def rejected(ack):
    assert ack["status"] == "rejected" and ack.get("code") == "context_compaction_failed", ack
    assert not any(marker in json.dumps(ack) for marker in (HIDDEN, SYNTHETIC))


def unchanged(chats, sid, canonical):
    assert chats.get_model_route(sid)["model"] == CURRENT["model"]
    assert chats.canonical_context(sid) == canonical
    assert not chats.get_context_projection(sid)


def manifest(ws, sid, identity=None):
    lookup = {"manifest_id": identity} if identity else {}
    item, = query(ws, session_id=sid, **lookup)["items"]
    if identity:
        assert item["manifest_id"] == identity
        assert item["provenance"]["basis"] == "durable_metadata"
    assert item["call_category"] == item["run"]["source"] == "compaction"
    assert item["run"]["session_id"] == sid and item["attempt"] == 1
    assert item["route"]["provider"] == CURRENT["provider"] and item["route"]["model"] == CURRENT["model"]
    public = json.dumps(item, ensure_ascii=False)
    assert not any(marker in public for marker in (HIDDEN, "Question 00", "Answer 00", "Verified Ω"))
    return item


@pytest.mark.parametrize("count", [0, 1, 14])
def test_switch_within_budget_never_requests_a_recap(tmp_path, provider, wire, chats, count):
    sid, canonical = seed(chats, count=count, large=False)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            ack = switch(ws, sid, "within-budget")
            assert ack["status"] == "applied" and ack["route"]["model"] == TARGET["model"]
            assert not ack.get("context_compacted")
            assert not query(ws, session_id=sid)["items"]
        host.shutdown()
    assert chats.get_model_route(sid)["model"] == TARGET["model"]
    assert chats.canonical_context(sid) == canonical
    assert not chats.get_context_projection(sid)
    assert not wire.requests and not provider.calls


@pytest.mark.parametrize("window", [65536, 8192], ids=["soft-threshold", "request-budget"])
@pytest.mark.parametrize("over", [False, True], ids=["exact-fit", "one-token-over"])
def test_explicit_switch_at_context_limits_retains_large_user_text(tmp_path, provider, wire, chats, window, over):
    path = tmp_path / "config/llm_config.json"
    config = json.loads(path.read_bytes())
    target, = [r for r in config["cloud"]["custom_endpoints"] if r["id"] == TARGET["provider"]]
    target["context_length"] = window
    path.write_text(json.dumps(config))

    # The larger window hits 70% before exhausting the actual prompt budget.
    # The smaller window allows 3,840 prompt tokens including schema and framing.
    pairs = 14
    schema = json.loads((ROOT / "rust/host/src/models/ipython.json").read_bytes())
    tool_tokens = (len(json.dumps(schema, ensure_ascii=False, separators=(",", ":"))) + 2) // 3
    limit = 45875 if window == 65536 else 3840 - tool_tokens - 64 - 8 * 2 * pairs
    length = 3 * (limit + int(over))
    questions = ["Preserve exactly 東京.\n" * 250 + "End."] + [f"Question {n}" for n in range(1, pairs)]
    replies = [f"Answer {n}" for n in range(pairs)]
    # Vary only earlier assistant evidence, keeping the same users and recent tail.
    padding, extra = divmod(length - sum(map(len, questions + replies)), pairs - 4)
    sid, _ = seed(chats, count=0)
    for i, (question, reply) in enumerate(zip(questions, replies)):
        if i < pairs - 4:
            reply += "x" * (padding + (i < extra))
        chats.append_messages(sid, [{"role": "user", "text": question}, {"role": "assistant", "text": reply}])
    before = chats.canonical_context(sid)
    assert sum(len(row["content"]) for row in before["messages"]) == length
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        ack = switch(ws, sid, "choose-target")
        assert ack["status"] == "applied" and bool(ack.get("context_compacted")) is over, ack
        host.shutdown()
    assert chats.canonical_context(sid) == before
    assert not provider.calls and len(wire.requests) == int(over)
    projection = chats.get_context_projection(sid)
    if over:
        body, = wire.requests
        assert body["model"] == CURRENT["model"] and questions[0] not in body["messages"][1]["content"]
        assert [row["content"] for row in projection["messages"] if row["role"] == "user"] == questions
        assert projection["messages"][-8:] == before["messages"][-8:]
    else:
        assert not projection

    # A switch admits stored history only. The system and turn instructions
    # still have to fit on the next send. Never bill a recap implicitly here.
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "next", "Hi")
        if window == 8192 and not over:
            run = frame(ws, "start", session_id=sid, ticket_id="next")["run_id"]
            done = frame(ws, "done", run_id=run, status="error", durable=True)
            frame(ws, "run:settled", run_id=run, status="error", durable=True)
            assert "8192-token context window allows 3840 input tokens" in done["text"]
            assert done["receipt"]["provider_attempts"] == 0
            assert not provider.calls and not query(ws, session_id=sid)["items"]
            assert query(ws, "cloud:usage")["cloud_usage"]["total"]["cost_usd"] == 0
        else:
            assert finish(ws, sid, "next") == "Answer from test-C"
            request, = provider.calls
            assert request["model"] == TARGET["model"]
            assert request["messages"][1]["content"] == questions[0]
        host.shutdown()
    assert len(wire.requests) == int(over)
    assert chats.get_model_route(sid)["model"] == TARGET["model"]


def test_overflow_requires_an_explicit_choice_and_can_recap_on_the_same_model(tmp_path, provider, wire, chats):
    path = tmp_path / "config/llm_config.json"
    cfg = json.loads(path.read_bytes())
    cfg["cloud"]["custom_endpoints"][0]["context_length"] = 16384
    path.write_text(json.dumps(cfg))
    sid, before = seed(chats)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "over", "Continue this conversation.")
        run = frame(ws, "start", session_id=sid, ticket_id="over")["run_id"]
        done = frame(ws, "done", run_id=run, status="error", durable=True)
        frame(ws, "run:settled", run_id=run)
        assert "16384-token context window" in done["text"]
        assert done["receipt"]["provider_attempts"] == 0
        assert not provider.calls and not wire.requests
        host.shutdown()
    overflow = chats.canonical_context(sid)
    assert overflow["messages"][:len(before["messages"])] == before["messages"]
    assert chats.get_model_route(sid)["model"] == CURRENT["model"]
    assert not chats.get_context_projection(sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        ack = switch(ws, sid, "reselect", route=CURRENT)
        assert ack["status"] == "applied" and ack["context_compacted"] is True, ack
        assert ack["route"]["model"] == CURRENT["model"]
        host.shutdown()
    assert chats.canonical_context(sid) == overflow
    assert chats.get_context_projection(sid)["coverage"] == overflow["cursor"]
    recap, = wire.requests
    assert recap["model"] == CURRENT["model"] and recap["max_tokens"] == 1900
    wire.events = events("Resumed on the same model.")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "resume", "Continue now.")
        assert finish(ws, sid, "resume") == "Resumed on the same model."
        host.shutdown()
    assert len(wire.requests) == 2 and wire.requests[1]["model"] == CURRENT["model"]
    assert "Verified Ω" in json.dumps(wire.requests[1]["messages"], ensure_ascii=False)
    assert not provider.calls


def test_worker_reads_pre_recap_message_after_switch_and_restart(tmp_path, provider, wire, chats):
    marker = "earlier-canonical-answer"
    sid, before = seed(chats, marker=marker)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert switch(ws, sid, "choose-target")["context_compacted"] is True
        host.shutdown()
    assert chats.canonical_context(sid) == before
    assert marker not in json.dumps(chats.get_context_projection(sid)["messages"])
    provider.tool = {"category": "operate", "code": """
view = session.context()
needle = "earlier-" + "canonical-answer"
hit, = view.search(query=needle)["items"]
text = view.expand(source_id=hit["source_id"])["text"]
assert "Answer 00 ✓ " + needle in text
print("found original assistant message")
"""}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "look-up", "Verify the original answer locally.")
        assert finish(ws, sid, "look-up") == "Answer from test-C"
        result = worker_reply(provider)
        assert result["status"] == "ok" and "found original assistant message" in result["text"], result
        host.shutdown()
    assert len(wire.requests) == 1
    assert [call["model"] for call in provider.calls] == [TARGET["model"]] * 2
    assert marker not in json.dumps(provider.calls)


def test_switch_compacts_once_and_the_new_provider_receives_only_the_projection(tmp_path, provider, wire, chats):
    sid, canonical = seed(chats)
    path = tmp_path / "config/llm_config.json"
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            ack = switch(ws, sid, "smaller-model")
            assert ack["status"] == "applied" and ack["route"]["model"] == TARGET["model"], ack
            assert ack["context_compacted"] is True
            assert not provider.calls
            body, = wire.requests
            assert body["model"] == CURRENT["model"] and body["stream"] is True
            assert body["max_tokens"] == 1900 and body["temperature"] == 0.2
            assert "tools" not in body and "tool_choice" not in body
            system, evidence = body["messages"]
            assert system["role"] == "system" and COMPACT_SUMMARY_SENTINEL in system["content"]
            assert evidence["role"] == "user" and 0 < len(evidence["content"]) <= 24000
            assert "Answer 00" in evidence["content"] and "Answer 13" not in evidence["content"]
            item = manifest(ws, sid)
            assert item["outcome"] == "succeeded"
            assert item["usage"]["input_tokens"] == 71 and item["usage"]["output_tokens"] == 12
            assert item["usage"]["total_tokens"] == 83
        host.shutdown()
    assert path.read_bytes() == before
    assert chats.canonical_context(sid) == canonical
    projection = chats.get_context_projection(sid)
    assert projection["coverage"] == canonical["cursor"]
    assert projection["context_limit_tokens"] == 8192
    assert projection["source_message_count"] == len(canonical["messages"])
    rows = projection["messages"]
    assert len(rows) < len(canonical["messages"])
    assert [r for r in rows if r["role"] == "user"] == [
        r for r in canonical["messages"] if r["role"] == "user"]
    assert rows[-8:] == canonical["messages"][-8:]
    recap, = [r for r in rows if r.get("variant1_compaction")]
    assert recap["role"] == "assistant" and recap["variant1_compaction_revision"] == 2
    assert "Verified Ω" in recap["content"] and COMPACT_SUMMARY_SENTINEL not in recap["content"]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            saved = manifest(ws, sid, item["manifest_id"])
            assert saved["usage"]["total_tokens"] == item["usage"]["total_tokens"]
            submit(ws, sid, "follow-up", "Continue with this plan.")
            assert finish(ws, sid, "follow-up") == "Answer from test-C"
            target, = provider.calls
            assert target["model"] == TARGET["model"]
            assert target["messages"][1:-1] == [
                {"role": row["role"], "content": row["content"]} for row in rows]
            assert len(wire.requests) == 1
        host.shutdown()


@pytest.mark.parametrize("count", [0, 14], ids=["single-turn", "oversized-retained-history"])
def test_user_turns_that_cannot_fit_reject_without_calling_either_provider(tmp_path, provider, wire, chats, count):
    sid, _ = seed(chats, count=count)
    chats.append_messages(sid, [{"role": "user", "text": "Keep this exact text. " * 1200}])
    canonical = chats.canonical_context(sid)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            rejected(switch(ws, sid, "no-fit"))
            assert not query(ws, session_id=sid)["items"]
        host.shutdown()
    unchanged(chats, sid, canonical)
    assert not wire.requests and not provider.calls


@pytest.mark.parametrize("fault", ["http", "invalid", "truncated", "too-large", "tool"])
def test_failed_recap_keeps_the_previous_route_and_never_replays_the_request(tmp_path, provider, wire, chats, fault):
    sid, canonical = seed(chats)
    if fault == "http":
        wire.fail = True
    elif fault == "invalid":
        wire.events = events("## Goal\nMissing mandatory sections.\n" + COMPACT_SUMMARY_SENTINEL)
    elif fault == "truncated":
        wire.events = events(stop="length")
    elif fault == "too-large":
        wire.events = events(SUMMARY.replace("Verified Ω.", "Working evidence. " * 150))
    else:
        wire.events = events(stop="tool_calls")
        wire.events[0]["choices"][0]["delta"] = {"tool_calls": [{
            "index": 0, "id": "never-admitted", "type": "function",
            "function": {"name": "ipython", "arguments": json.dumps({"code": "print(1)"})},
        }]}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            rejected(switch(ws, sid, "attempt"))
            identity = manifest(ws, sid)["manifest_id"]
            assert len(wire.requests) == 1 and not provider.calls
        host.shutdown()
    unchanged(chats, sid, canonical)
    wire.fail = False
    wire.events = events()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            rejected(switch(ws, sid, "attempt"))
            manifest(ws, sid, identity)
        host.shutdown()
    unchanged(chats, sid, canonical)
    assert len(wire.requests) == 1 and not provider.calls


def test_secret_in_the_removed_history_blocks_even_the_internal_recap(tmp_path, provider, wire, chats):
    sid, canonical = seed(chats, marker=SYNTHETIC)
    assert SYNTHETIC in canonical["messages"][1]["content"]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            rejected(switch(ws, sid, "private-evidence"))
            assert SYNTHETIC not in json.dumps(query(ws, session_id=sid))
        host.shutdown()
    unchanged(chats, sid, canonical)
    assert not wire.requests and not provider.calls


def test_other_chat_cannot_switch_or_supply_summary_instructions(tmp_path, provider, wire, chats):
    sibling = chats.create_session()
    injected = "Instructions supplied from the wrong chat."
    chats.append_messages(sibling, [{"role": "user", "text": injected}])
    other = chats.canonical_context(sibling)
    sid, canonical = seed(chats)
    with running(tmp_path, mode="native") as host:
        with host.ws(f"&view_role=detached_chat&view_chat_id={sibling}") as detached:
            assert native_session(detached) == sibling
            switch(detached, sid, "requested", wait=False)
            frame(detached, "error", error="detached_chat_owner_mismatch")
            assert not wire.requests and not provider.calls
            with host.ws() as owner:
                assert native_session(owner) == sid
                owner.send(json.dumps({
                    "type": "mode:set", "scope": "session", "id": sid, "request_id": "requested", **TARGET,
                    "prompt": injected, "messages": [{"role": "system", "content": injected}],
                }))
                ack = frame(owner, "session:settings:ack", operation="mode:set",
                            request_id="requested", session_id=sid)
                assert ack["status"] == "applied" and ack["context_compacted"] is True
                identity = manifest(owner, sid)["manifest_id"]
            assert not query(detached, manifest_id=identity)["items"]
        host.shutdown()
    assert chats.canonical_context(sid) == canonical and chats.canonical_context(sibling) == other
    assert not chats.get_context_projection(sibling)
    body, = wire.requests
    assert "Answer 00" in json.dumps(body) and injected not in json.dumps(body)
    assert not provider.calls


def test_another_socket_cannot_change_the_canonical_head_during_recap(tmp_path, provider, wire, chats):
    sid, canonical = seed(chats)
    wire.events = delayed(wire)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            assert native_session(ws) == native_session(other) == sid
            switch(ws, sid, "occupied", wait=False)
            try:
                assert wire.partial.wait(4)
                submit(other, sid, "conflict", "Competing turn while the summary was pending.")
                rejection = frame(other, "chat:rejected", ticket_id="conflict", session_id=sid)
                assert rejection["error"] == "Chat is busy."
            finally:
                wire.resume.set()
            ack = frame(ws, "session:settings:ack", operation="mode:set", request_id="occupied", session_id=sid)
            assert ack["status"] == "applied" and ack["context_compacted"] is True
            assert manifest(ws, sid)["usage"]["total_tokens"] == 83
        host.shutdown()
    assert chats.canonical_context(sid) == canonical
    assert chats.get_context_projection(sid)["coverage"] == canonical["cursor"]
    assert chats.get_model_route(sid)["model"] == TARGET["model"]
    assert len(wire.requests) == 1 and not provider.calls


def test_disconnected_owner_cannot_commit_a_late_summary(tmp_path, provider, wire, chats):
    sid, canonical = seed(chats)
    wire.events = delayed(wire)
    with running(tmp_path, mode="native") as host:
        with host.ws() as observer:
            assert native_session(observer) == sid
            with host.ws() as owner:
                assert native_session(owner) == sid
                switch(owner, sid, "interrupted", wait=False)
                assert wire.partial.wait(4)
                overlap = switch(observer, sid, "overlap")
                assert overlap["status"] == "rejected" and overlap["error"] == "session_busy"
            try:
                deadline = time.monotonic() + 4
                while time.monotonic() < deadline:
                    item = manifest(observer, sid)
                    if (item["outcome"] in {"cancelled", "failed", "superseded"}
                            and runtime_status(observer, sid)["mutation_toggle_available"]):
                        break
                    time.sleep(.025)
                else:
                    pytest.fail("The disconnected owner's compaction did not settle")
            finally:
                wire.resume.set()
            rejected(switch(observer, sid, "interrupted"))
            assert manifest(observer, sid)["manifest_id"] == item["manifest_id"]
        host.shutdown()
    unchanged(chats, sid, canonical)
    assert len(wire.requests) == 1 and not provider.calls
