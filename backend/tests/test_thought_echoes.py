"""A model call can expose the same display text through two channels."""

import asyncio
from copy import deepcopy
from types import SimpleNamespace

import pytest

from reasoning_summaries import ReasoningBuffer, ResponsesSummary, SUMMARY_TEXT_LIMIT
from tests.support.conversation_sessions import open_sessions


REASONING = "provider_reasoning"
SUMMARY = "provider_summary"


@pytest.mark.parametrize("first,second", [(REASONING, SUMMARY), (SUMMARY, REASONING)])
@pytest.mark.parametrize("status", ["done", "discarded", "cancelled"])
async def test_mirror_keeps_the_first_live_identity_across_delayed_updates(first, second, status):
    output = []
    relay = ReasoningBuffer(SimpleNamespace(summary_event=output.append))
    attempt = ReasoningBuffer(relay)
    await attempt.returned_thought("Inspect", first)
    await attempt.returned_thought("Inspecting the result", second)
    await attempt.returned_thought("ing the ", first)
    await attempt.returned_thought(".", second)
    await attempt.returned_thought("result.", first)
    tasks = [stream.delivery for stream in attempt._returned.values() if stream.delivery]
    assert tasks
    await asyncio.wait_for(asyncio.gather(*tasks), timeout=2)
    assert {event["source"] for event in output} == {first}
    assert output[-1]["text"] == "Inspecting the result." and output[-1]["status"] == "running"
    await attempt.finish(status)
    await relay.finish(status)
    assert len(relay.events) == 1
    assert len({event["summary_id"] for event in output}) == 1
    assert [event["status"] for event in output if event["status"] != "running"] == [status]


@pytest.mark.parametrize("second", [
    "Inspecting", "Inspecting the result. More detail.", "Inspecting\nDifferent body.",
])
async def test_matching_prefix_is_not_enough_to_drop_a_second_channel(second):
    output = []
    sink = ReasoningBuffer(SimpleNamespace(summary_event=output.append))
    await sink.returned_thought("Inspecting the result.", REASONING)
    await sink.returned_thought("Inspecting", SUMMARY)
    assert len(output) == 1
    await sink.returned_thought(second[len("Inspecting"):], SUMMARY)
    await sink.finish("done")
    assert [(e["source"], e["text"]) for e in output if e["status"] == "done"] == [
        (REASONING, "Inspecting the result."), (SUMMARY, second),
    ]


async def test_responses_summary_and_readable_delta_pair_only_inside_one_attempt():
    output = []
    relay = ReasoningBuffer(SimpleNamespace(summary_event=output.append))
    for status in ("discarded", "done"):
        attempt = ReasoningBuffer(relay)
        summary = ResponsesSummary()
        summary.observe({"type": "response.reasoning_summary_text.delta", "delta": "Inspecting"})
        await summary.progress(attempt)
        await attempt.returned_thought("Inspecting", REASONING)
        summary.publish(attempt)
        if status == "done":
            attempt.replay(relay)
        await attempt.finish(status)
    await relay.finish("done")
    assert [e["status"] for e in output] == ["running", "discarded", "running", "done"]
    assert output[0]["summary_id"] != output[-1]["summary_id"]
    assert relay.public_text() == "Inspecting"


def thought(identity, source, segment, time, *, text="Inspecting", status="done"):
    return {"id": identity, "source": source, "segment": segment, "ts": time, "summary_revision": 3,
            "kind": "thinking", "status": status, "label": "Thought", "detail": text}


def test_old_transcript_and_its_client_annotations_reopen_without_mirrors(tmp_path):
    sessions = open_sessions(tmp_path)
    sid = sessions.create_session()
    thoughts = [
        thought("a", REASONING, 1, 10), thought("b", SUMMARY, 1, 11),
        thought("c", SUMMARY, 2, 30), thought("d", REASONING, 2, 31),
        thought("e", REASONING, 3, 50, text="Inspecting\nFirst"),
        thought("f", SUMMARY, 3, 51, text="Inspecting\nSecond"),
    ]
    sessions.append_messages(sid, [{"role": "user", "text": "task"},
        {"role": "assistant", "text": "answer", "provider_summaries": thoughts}])
    # Old clients wrote an annotation with both IDs and no source metadata.
    sessions.annotate_last_assistant(sid, steps=[
        *[{"id": row["id"], "kind": "thinking", "label": "Thought", "detail": "clipped"} for row in thoughts],
        {"id": "python", "kind": "tool", "label": "Ran Python", "ts": 20},
    ])
    reopened = open_sessions(tmp_path)
    row = reopened.get_session(sid)["messages"][-1]
    assert [e["id"] for e in row["provider_summaries"]] == ["a", "c", "e", "f"]
    assert [e["id"] for e in row["steps"]] == ["a", "python", "c", "e", "f"]
    assert row["steps"][0]["detail"] == "Inspecting"
    assert reopened.project_messages_for_display([row]) == [row]


def test_history_pairs_only_complete_opposite_channels_once_per_segment(tmp_path):
    sessions = open_sessions(tmp_path)
    thoughts = [
        thought("a", REASONING, 1, 10), thought("b", REASONING, 1, 11), thought("c", SUMMARY, 1, 12),
        thought("d", SUMMARY, 2, 13), thought("e", REASONING, 3, 14),
        thought("f", SUMMARY, 3, 15, status="discarded"), thought("g", SUMMARY, 3, 16, status="cancelled"),
        thought("h", REASONING, None, 17), thought("i", SUMMARY, None, 18),
        thought("j", REASONING, 4, 19, text=""), thought("k", SUMMARY, 4, 20, text=""),
    ]
    rows = [{"role": "assistant", "provider_summaries": thoughts}]
    before = deepcopy(rows)
    projected = sessions.project_messages_for_display(rows)[0]
    assert [s["id"] for s in projected["steps"]] == list("abdefghijk")
    assert rows == before


def test_different_tails_hidden_by_the_same_preview_do_not_prove_an_echo(tmp_path):
    sessions = open_sessions(tmp_path)
    prefix = "x" * SUMMARY_TEXT_LIMIT
    thoughts = [
        thought("a", REASONING, 1, 10, text=prefix + "first"),
        thought("b", SUMMARY, 1, 11, text=prefix + "other"),
    ]
    display = sessions.project_messages_for_display([{"role": "assistant", "provider_summaries": thoughts}])
    left, right = display[0]["steps"]
    assert left["detail"] == right["detail"] and left["detail"].endswith(" characters total]")
    assert (left["id"], right["id"]) == ("a", "b")
