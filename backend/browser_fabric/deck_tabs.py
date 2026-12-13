"""Deck browser tabs and their runs: run-end cleanup and fail-closed mentions.

The Deck retains tabs presented to the user. When the run ends, the Deck
closes temporary unmarked tabs (they stay in its reopen history). A tab
the user mentions in a message resolves only to that exact tab; if it closed
or changed, the model is told it is unavailable and never given another tab.
"""

from __future__ import annotations

import logging
from typing import Any, Awaitable, Callable, Mapping

from background_tasks import OwnedTaskSet
from tab_mentions import MAX_TAB_MENTIONS, clean_tab_id, tab_mention_note

_LOG = logging.getLogger(__name__)
_CLEANUP_TASKS = OwnedTaskSet()
MAX_TAB_REFERENCES = MAX_TAB_MENTIONS

Request = Callable[..., Awaitable[dict[str, Any]]]


def _request() -> Request:
    from browser_fabric.interactive import request_host

    return request_host


async def cleanup_run_tabs(owner_chat_id: str, run_id: str, *, request: Request | None = None) -> None:
    """Ask the Deck to close this run's remaining temporary agent tabs.

    A closed or missing Deck is fine: it reconciles against the active runs
    it receives when it registers again.
    """

    if not owner_chat_id or not run_id:
        return
    try:
        result = await (request or _request())(
            {"action": "cleanup_run", "owner_chat_id": owner_chat_id, "run_id": run_id},
            timeout=10.0,
        )
        closed = result.get("closed") if isinstance(result, Mapping) else None
        if isinstance(closed, list) and closed:
            _LOG.info("Deck run %s closed %d temporary browser tab(s) at cleanup", run_id, len(closed))
    except Exception as exc:
        _LOG.debug("Deck tab cleanup for run %s deferred: %s", run_id, type(exc).__name__)


def schedule_run_cleanup(owner_chat_id: str, run_id: str) -> None:
    """Run-end listener entry point; must be called on the event loop."""

    _CLEANUP_TASKS.spawn(
        cleanup_run_tabs(owner_chat_id, run_id), name=f"deck-tab-cleanup:{run_id[:24]}",
    )


def _clean_reference(raw: Any) -> dict[str, str] | None:
    if not isinstance(raw, Mapping) or raw.get("kind") != "browser_tab":
        return None
    tab_id = clean_tab_id(raw.get("tab_id"))
    if not tab_id:
        return None
    return {
        "tab_id": tab_id,
        "owner_chat_id": str(raw.get("owner_chat_id") or "").strip()[:200],
        "title": str(raw.get("title") or "")[:300],
        "url": str(raw.get("url") or "")[:2000],
    }


async def resolve_tab_references(
    references: Any, owner_chat_id: str, *, request: Request | None = None,
) -> str:
    """Model-facing notes for the browser tabs a user mentioned.

    Each mention resolves only to the exact tab the user accepted: same id,
    same owner chat, same title and URL. Anything else is reported as
    unavailable, so the model never substitutes another tab.
    """

    rows = [
        row for row in (
            _clean_reference(item) for item in (references if isinstance(references, list) else [])
        ) if row is not None
    ][:MAX_TAB_REFERENCES]
    if not rows:
        return ""
    live: dict[str, Mapping[str, Any]] = {}
    try:
        result = await (request or _request())(
            {"action": "tabs", "owner_chat_id": owner_chat_id}, timeout=5.0,
        )
        if result.get("ok", True) is not True:
            raise ValueError("tab inventory failed")
        for tab in result.get("tabs") or ():
            if not isinstance(tab, Mapping) or tab.get("owner_chat_id") != owner_chat_id:
                raise ValueError("tab owner mismatch")
            identity = tab.get("id") or tab.get("tab_id")
            if not identity or identity in live or tab.get("tab_id", identity) != identity:
                raise ValueError("ambiguous tab identity")
            live[identity] = tab
    except Exception:
        live = {}
    notes = []
    for row in rows:
        if row["owner_chat_id"] and row["owner_chat_id"] != owner_chat_id:
            notes.append("[Mentioned browser tab is unavailable in this chat. Do not substitute another tab.]")
            continue
        tab = live.get(row["tab_id"])
        same = bool(
            tab is not None
            and str(tab.get("title") or "") == row["title"]
            and str(tab.get("url") or "") == row["url"]
        )
        notes.append(tab_mention_note(row["tab_id"], row["title"], row["url"], available=same))
    return "\n\n".join(notes)


__all__ = [
    "MAX_TAB_REFERENCES",
    "cleanup_run_tabs",
    "resolve_tab_references",
    "schedule_run_cleanup",
]
