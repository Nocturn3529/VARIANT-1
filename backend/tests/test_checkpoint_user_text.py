"""Host projections never become previously submitted user text."""

from copy import deepcopy
from types import SimpleNamespace

import pytest

from agent_engine.snapshot_utils import run_state_resume_summary, summarize_run_state_for_log
from chat_context_stage import append_current_context
from chat_turn_plan import recovery_input
from core_invariants import canonical_digest
from message_context_extents import HOST_CONTEXT_PREFIX_KEY, HOST_CONTEXT_SUFFIX_KEY, checkpoint_user_text


def sample(text):
    goal = append_current_context(text, current_context="private overlay")
    prefix = "run state\n\n"
    return {
        "run_id": "main", "chat_id": "A", "host_context_extents_revision": 1,
        "task": {"goal": goal}, "goal": goal,
        "messages": [
            {"role": "system", "content": "", "_variant1_context_receipt": {"items": [{
                "kind": "current_user", "source": "user", "trust": "user_supplied",
                "reason": "current_turn", "decision": "kept",
                "chars_before": len(text), "chars_after": len(goal),
            }]}},
            {"role": "user", "content": prefix + goal, HOST_CONTEXT_PREFIX_KEY: len(prefix),
             HOST_CONTEXT_SUFFIX_KEY: len(goal) - len(text)},
            {"role": "assistant", "content": "done"},
        ],
    }


def test_user_syntax_and_original_graph_survive_preview():
    text = append_current_context("😊 user quote", current_context="typed literally")
    state = sample(text)
    before = deepcopy(state)
    assert checkpoint_user_text(state) == text
    assert run_state_resume_summary(state)["goal"] == text
    assert summarize_run_state_for_log(state)["goal"] == text[:120]
    assert state == before
    raw = {"task": {"goal": text}}
    assert checkpoint_user_text(raw) is None
    assert checkpoint_user_text(raw, canonical_digest({"text": text})) == text
    assert checkpoint_user_text({"goal": "plain legacy message"}) == "plain legacy message"


@pytest.mark.parametrize("field", [HOST_CONTEXT_PREFIX_KEY, HOST_CONTEXT_SUFFIX_KEY])
@pytest.mark.parametrize("size", [None, True, -1, 0, 2, 100000, 1.5])
def test_untrusted_extents_alone_cannot_rewrite_the_original_message(field, size):
    text = append_current_context("Ω user quote", current_context="typed literally") + " another word"
    state = sample(text)
    state["messages"][1][field] = size
    assert checkpoint_user_text(state) is None
    assert not summarize_run_state_for_log(state)["goal"]
    assert not run_state_resume_summary(state)["goal"]
    assert checkpoint_user_text(state, canonical_digest({"text": text})) == text


def test_stale_extent_and_a_quoted_wrapper_require_independent_proof():
    text = append_current_context("do not truncate", current_context="literal text")
    state = sample(text)
    state["messages"][1][HOST_CONTEXT_SUFFIX_KEY] = len(state["goal"]) - len("do not truncate")
    assert checkpoint_user_text(state) is None
    assert checkpoint_user_text(state, canonical_digest({"text": text})) == text
    assert checkpoint_user_text(state, canonical_digest({"text": "something else"})) is None


def test_an_unrelated_ticket_or_changed_input_cannot_be_approved_by_length():
    state = sample("ABBA")
    assert checkpoint_user_text(state, canonical_digest({"text": "BAAB"})) is None


def test_attachment_projection_uses_only_the_composer_text():
    state = sample("read it\n\n[Attached file: note.txt]\nexample body")
    claim = state["messages"][0]["_variant1_context_receipt"]["items"][0]
    claim.update(chars_before=len("read it"), decision="projected")
    assert checkpoint_user_text(state) == "read it"
    assert run_state_resume_summary(state)["goal"] == "read it"
    assert summarize_run_state_for_log(state)["goal"] == "read it"


def test_recovery_requires_same_chat_before_reading_the_run_ticket():
    text = "限り"
    state = sample(text)
    state.pop("host_context_extents_revision")
    calls = []

    def lookup(chat, run):
        calls.append((chat, run))
        return canonical_digest({"text": text})

    registry = SimpleNamespace(repository=SimpleNamespace(initial_submission_fingerprint=lookup))
    assert recovery_input(state, "B", registry) is None and not calls
    assert recovery_input(state, "A", registry) == text and calls == [("A", "main")]
