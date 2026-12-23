from __future__ import annotations

import json
import math
from dataclasses import dataclass
from typing import Any

from agent_engine.errors import DurableCheckpointUnavailable
from agent_engine.run_contract import validate_checkpoint_contract
from agent_engine.snapshot_store import RunSnapshotStore, StoredRunSnapshot
from agent_engine.snapshot_utils import is_incomplete_run_state, subagent_thread_id
from core_invariants import canonical_digest, canonical_json
from work_fabric.jobs import UnknownJobEffect

from .child_assignment import ChildAssignment
from .profiles import WORKER_GRAPH_REVISION


class ReplacedChildClaim(UnknownJobEffect):
    pass


def _require(condition: bool) -> None:
    if not condition:
        raise DurableCheckpointUnavailable(
            "The saved run could not be matched to this child assignment. "
            "Review its progress before requesting new work."
        )


def _thread(owner: ChildAssignment, row: Any) -> str:
    fields = (
        owner.parent_chat, owner.child_id, owner.child_chat, owner.job_id, owner.generation,
        owner.scope.to_dict(), row["task_text"], row["context_text"],
    )
    return "subagent:v2:" + canonical_digest(fields)


def _validate_head(head: StoredRunSnapshot, thread: str, scope: dict, task: str) -> None:
    state = head.state
    _require(
        head.cursor.thread_id == thread == state.get("thread_id")
        and head.source == state.get("source") == "subagent"
        and head.status == state.get("status") == "running"
        and isinstance(head.run_id, str) and bool(head.run_id.strip())
        and head.run_id == head.run_id.strip() == state.get("run_id")
        and state.get("goal") == task.strip()
        and state.get("chat_id", scope["chat_id"]) == scope["chat_id"]
        and canonical_json(state.get("work_scope")) == canonical_json(scope)
        and is_incomplete_run_state(state)
    )
    validated, _ = validate_checkpoint_contract(
        state, expected_source="subagent", expected_revision=WORKER_GRAPH_REVISION,
    )
    _require(validated is not None)


def _owns_outcome(row: Any, outcome: Any) -> bool:
    return (
        isinstance(outcome, dict) and outcome.get("child_id") == row["child_id"]
        and type(outcome.get("generation")) is int and outcome["generation"] == row["run_generation"]
        and outcome.get("run_id") == row["outcome_run_id"]
    )


@dataclass(slots=True)
class ChildClaim:
    row: Any
    started_at: float
    run_id: str

    def matches(self, current: Any) -> bool:
        fields = (
            "task_text", "context_text", "project_roots_json", "model_route_json",
            "result_text", "artifact_ref", "terminal_reason", "error", "usage_json", "completed_at",
        )
        if (
            current is None or current["started_at"] != self.started_at
            or current["outcome_run_id"] != self.run_id
            or any(current[k] != self.row[k] for k in fields)
        ):
            return False
        if current["outcome_json"] == self.row["outcome_json"]:
            return True
        try:
            return (
                bool(self.run_id) and json.loads(self.row["outcome_json"]) == {}
                and _owns_outcome(current, json.loads(current["outcome_json"]))
            )
        except (TypeError, ValueError):
            return False

    def check(self, db: Any) -> None:
        current = db.execute(
            "SELECT * FROM astb_child_handle WHERE child_id=?", (self.row["child_id"],),
        ).fetchone()
        if not self.matches(current):
            raise ReplacedChildClaim("The saved assignment changed during recovery.")


@dataclass(frozen=True, slots=True)
class ChildCheckpoint:
    store: RunSnapshotStore
    thread_id: str
    head: StoredRunSnapshot | None
    legacy: bool
    scope: dict
    task: str

    @staticmethod
    def require_unsettled(row: Any) -> None:
        _require(
            row["completed_at"] is None
            and not any(row[k] for k in ("result_text", "artifact_ref", "terminal_reason", "error"))
            and json.loads(row["usage_json"]) == {}
        )

    @classmethod
    async def select(cls, store: RunSnapshotStore, owner: ChildAssignment, row: Any) -> ChildCheckpoint:
        owner.require_current(row)
        _require(bool(owner.job_id and owner.child_chat and row["task_text"].strip()))
        cls.require_unsettled(row)
        scope = owner.scope.with_updates(chat_id=owner.child_chat).to_dict(include_empty=False)
        thread = _thread(owner, row)
        head = await store.load_head(thread)
        outcome = json.loads(row["outcome_json"])
        if row["status"] == "queued":
            _require(
                row["started_at"] is None and row["outcome_run_id"] == ""
                and outcome == {} and head is None
            )
            return cls(store, thread, None, False, scope, row["task_text"])

        _require(
            row["status"] in ("running", "interrupted")
            and type(row["started_at"]) in (float, int) and math.isfinite(row["started_at"])
            and row["started_at"] > 0
            and isinstance(row["outcome_run_id"], str) and bool(row["outcome_run_id"].strip())
        )
        legacy = head is None
        if legacy:
            thread = subagent_thread_id(
                parent_thread_id=owner.parent_chat, task=row["task_text"],
                instructions=row["context_text"],
            )
            head = await store.load_head(thread)

        if head is None:
            raise DurableCheckpointUnavailable("This child has no matching saved run. Review its progress.")
        if legacy:
            _require(row["outcome_run_id"] == head.run_id and (owner.generation == 1 or outcome != {}))
        _validate_head(head, thread, scope, row["task_text"])
        if outcome != {}:
            _require(row["outcome_run_id"] == head.run_id and _owns_outcome(row, outcome))
        return cls(store, thread, head, legacy, scope, row["task_text"])

    async def load_head(self, thread_id: str) -> StoredRunSnapshot | None:
        _require(thread_id == self.thread_id)
        current = await self.store.load_head(thread_id)
        _require(current == self.head)
        if current is not None:
            _validate_head(current, self.thread_id, self.scope, self.task)
        return current

    async def commit_boundary(self, state: dict, **kwargs: Any):
        _require(
            state.get("thread_id") == self.thread_id and state.get("source") == "subagent"
            and canonical_json(state.get("work_scope")) == canonical_json(self.scope)
            and (self.head is None or state.get("run_id") == self.head.run_id)
        )
        return await self.store.commit_boundary(state, **kwargs)
