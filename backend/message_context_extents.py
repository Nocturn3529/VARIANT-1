"""Exact provenance extents for ephemeral host context in user messages."""

from __future__ import annotations

import copy
from typing import Any, Mapping


CURRENT_CONTEXT_START = (
    "\n\n---\nHarness context for this turn (use only when relevant; the current "
    "user request takes precedence):\n\n<variant1_current_context>\n"
)
CURRENT_CONTEXT_END = "\n</variant1_current_context>"
HOST_CONTEXT_EXTENTS_REVISION = 1
HOST_CONTEXT_PREFIX_KEY = "variant1_host_context_prefix_chars"
HOST_CONTEXT_SUFFIX_KEY = "variant1_host_context_suffix_chars"


def _extent(row: Mapping[str, Any], key: str) -> int:
    if key not in row:
        return 0
    value = row[key]
    if type(value) is not int or value < 0:
        raise ValueError(f"invalid recorded host-context extent: {key}")
    return value


def strip_recorded_host_context(row: Mapping[str, Any]) -> dict[str, Any]:
    """Remove only construction-time host extents from one copied message."""

    clean = copy.deepcopy(dict(row))
    prefix = _extent(clean, HOST_CONTEXT_PREFIX_KEY)
    suffix = _extent(clean, HOST_CONTEXT_SUFFIX_KEY)
    clean.pop(HOST_CONTEXT_PREFIX_KEY, None)
    clean.pop(HOST_CONTEXT_SUFFIX_KEY, None)
    if not prefix and not suffix:
        return clean
    content = clean.get("content")
    if not isinstance(content, str) or prefix + suffix > len(content):
        raise ValueError("invalid recorded host-context extent")
    stop = len(content) - suffix if suffix else len(content)
    clean["content"] = content[prefix:stop]
    return clean


def _recorded_request(state: Mapping[str, Any], goal: str, *, ticketed: bool) -> str | None:
    revision = state.get("host_context_extents_revision")
    if type(revision) is not int or revision != HOST_CONTEXT_EXTENTS_REVISION:
        return None
    messages = state.get("messages")
    if not isinstance(messages, list) or not messages or not isinstance(messages[0], dict):
        return None
    receipt = messages[0].get("_variant1_context_receipt")
    if not isinstance(receipt, dict) or not isinstance(receipt.get("items"), list):
        return None
    claims = [item for item in receipt["items"] if isinstance(item, dict)
              and item.get("kind") == "current_user" and item.get("reason") == "current_turn"]
    if len(claims) != 1:
        return None
    claim = claims[0]
    before, after = claim.get("chars_before"), claim.get("chars_after")
    if (type(before) is not int or type(after) is not int or after != len(goal)
            or claim.get("source") != "user" or claim.get("trust") != "user_supplied"):
        return None
    for row in reversed(messages):
        if not isinstance(row, dict) or row.get("role") != "user":
            continue
        content = row.get("content")
        if not isinstance(content, str) or not content.endswith(goal):
            continue
        try:
            prefix = _extent(row, HOST_CONTEXT_PREFIX_KEY)
            suffix = _extent(row, HOST_CONTEXT_SUFFIX_KEY)
        except ValueError:
            return None
        if prefix + len(goal) != len(content) or suffix >= len(goal):
            return None
        boundary = len(goal) - suffix
        if not goal.startswith(CURRENT_CONTEXT_START, boundary) or not goal.endswith(CURRENT_CONTEXT_END):
            return None
        if claim.get("decision") == "kept" and before == boundary and not ticketed:
            return goal[:boundary]
        if claim.get("decision") == "projected" and 0 < before < boundary:
            if goal.startswith("\n\n", before):
                return goal[:before]
        return None
    return None


def checkpoint_user_text(state: Mapping[str, Any], fingerprint: str = "") -> str | None:
    task = state.get("task")
    goal = (task.get("goal") if isinstance(task, dict) else None) or state.get("goal") or state.get("title")
    if not isinstance(goal, str) or not goal.strip():
        return None
    if not any(marker in goal for marker in (
        "\n\n---\nHarness context for this turn", "<variant1_current_context>", "</variant1_current_context>",
    )):
        return goal.strip()
    if fingerprint:
        from core_invariants import canonical_digest

        if canonical_digest({"text": goal}) == fingerprint:
            return goal
        if goal.endswith(CURRENT_CONTEXT_END):
            start = 0
            for _ in range(8):
                boundary = goal.find(CURRENT_CONTEXT_START, start)
                if boundary < 0:
                    break
                if boundary and canonical_digest({"text": goal[:boundary]}) == fingerprint:
                    return goal[:boundary]
                start = boundary + len(CURRENT_CONTEXT_START)
    return _recorded_request(state, goal, ticketed=bool(fingerprint))


def canonical_user_overlay(
    messages: list[dict],
    canonical_messages: list[dict],
    *,
    extent_revision: int | None,
) -> list[dict]:
    """Restore user content from verified canonical order without marker guessing.

    Extent-aware projections must reduce exactly to canonical user content.  A
    legacy projection may prepend application context to that exact content;
    canonical coverage, exact suffix correspondence, and ordered one-to-one
    matching authorize replacing only the user field.
    Assistant summaries and tool call/result boundaries remain unchanged.
    """

    if extent_revision is not None and (
        type(extent_revision) is not int
        or extent_revision != HOST_CONTEXT_EXTENTS_REVISION
    ):
        raise ValueError("invalid host-context extent revision")
    projected = [strip_recorded_host_context(row) for row in messages]
    projected = [
        row for row in projected
        if row.get("content") or row.get("tool_calls") or row.get("role") == "tool"
    ]
    projected_users = [row for row in projected if row.get("role") == "user"]
    canonical_users = [
        row for row in canonical_messages
        if row.get("role") == "user" and isinstance(row.get("content"), str)
    ]
    if len(projected_users) != len(canonical_users):
        raise ValueError("projected user history does not match canonical coverage")
    extent_aware = extent_revision == HOST_CONTEXT_EXTENTS_REVISION
    for projected_row, canonical_row in zip(projected_users, canonical_users):
        projected_content = projected_row.get("content")
        canonical_content = canonical_row.get("content")
        if not isinstance(projected_content, str) or not isinstance(canonical_content, str):
            raise ValueError("unsupported canonical user content")
        if extent_aware:
            if projected_content != canonical_content:
                raise ValueError("extent-aware user history differs from canonical coverage")
        elif projected_content != canonical_content:
            if not canonical_content or not projected_content.endswith(canonical_content):
                raise ValueError("legacy user history lacks canonical suffix correspondence")
        projected_row["content"] = canonical_content
    return projected


__all__ = [
    "CURRENT_CONTEXT_START",
    "CURRENT_CONTEXT_END",
    "checkpoint_user_text",
    "HOST_CONTEXT_EXTENTS_REVISION",
    "HOST_CONTEXT_PREFIX_KEY",
    "HOST_CONTEXT_SUFFIX_KEY",
    "canonical_user_overlay",
    "strip_recorded_host_context",
]
