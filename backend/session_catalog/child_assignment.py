"""Match a child Work assignment against its saved generation and execution scope."""

from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Any

from work_fabric.models import JobRecord
from work_fabric.scope import WorkScope, coerce_work_scope


CHILD_EXECUTION_JOB = "child.execute.v1"
RUNNABLE = ("queued", "running", "interrupted")


def saved_scope(row: Any) -> WorkScope:
    return coerce_work_scope(json.loads(row["work_scope_json"] or "{}"))


@dataclass(frozen=True, slots=True)
class ChildAssignment:
    child_id: str
    child_chat: str
    parent_chat: str
    job_id: str
    generation: int
    scope_json: str
    scope: WorkScope
    deletion_state: str

    @classmethod
    def capture(cls, row: Any, *, cleanup: bool = False) -> ChildAssignment:
        scope = saved_scope(row)
        current = cls(
            child_id=row["child_id"], child_chat=row["child_chat_id"], parent_chat=row["parent_chat_id"],
            job_id=row["work_job_id"], generation=row["run_generation"], scope_json=row["work_scope_json"],
            scope=scope.with_updates(chat_id=row["parent_chat_id"]), deletion_state=row["deletion_state"],
        )
        if (
            not current.child_id or not current.parent_chat
            or (not current.child_chat and (current.job_id or row["status"] not in ("completed", "failed", "cancelled")))
            or type(current.generation) is not int or current.generation < 1
            or scope.chat_id not in ("", current.child_chat, current.parent_chat)
            or (current.deletion_state and not (cleanup and current.deletion_state in ("failed", "cleaning")))
        ):
            raise RuntimeError("Inactive child Work assignment")
        return current

    @classmethod
    def bind(cls, row: Any, job: JobRecord) -> ChildAssignment:
        current = cls.capture(row)
        current.require_job(job)
        return current

    def require_job(self, job: JobRecord) -> None:
        manifest = job.input_manifest
        if (
            not self.job_id or job.kind != CHILD_EXECUTION_JOB or job.job_id != self.job_id
            or job.owner_kind != "child" or job.owner_id != self.child_id
            or job.scope != self.scope or manifest.get("child_id") != self.child_id
            or type(manifest.get("generation")) is not int or manifest["generation"] != self.generation
        ):
            raise RuntimeError("Stale child Work assignment")

    def matches(self, row: Any) -> bool:
        return (
            row is not None and row["deletion_state"] == self.deletion_state
            and row["child_id"] == self.child_id and row["child_chat_id"] == self.child_chat
            and row["parent_chat_id"] == self.parent_chat and row["work_job_id"] == self.job_id
            and row["run_generation"] == self.generation and row["work_scope_json"] == self.scope_json
        )

    def require_current(self, row: Any) -> None:
        if not self.matches(row):
            raise RuntimeError("Child Work assignment changed")

    @staticmethod
    def stored(conn: Any, child_id: str) -> Any:
        return conn.execute(
            "SELECT child_id,child_chat_id,parent_chat_id,run_generation,work_job_id,"
            "work_scope_json,deletion_state,status FROM astb_child_handle WHERE child_id=?",
            (child_id,),
        ).fetchone()

    def check_in_transaction(self, conn: Any, child_id: str, *, running: bool = True) -> None:
        row = self.stored(conn, child_id)
        self.require_current(row)
        if row["status"] not in (("running",) if running else RUNNABLE):
            raise RuntimeError("Child Work assignment is no longer active")

    def request_stop(self, conn: Any, work: Any, reason: str) -> JobRecord | None:
        job = work.jobs.get(self.job_id) if self.job_id and work is not None else None
        self.require_current(self.stored(conn, self.child_id))
        if not self.job_id:
            return None
        if job is None:
            raise RuntimeError("Child Work job is unavailable")
        self.require_job(job)
        if job.terminal:
            return None
        if type(job.revision) is not int or job.revision < 1:
            raise RuntimeError("Invalid child Work revision")
        receipt = work.jobs.cancel(self.job_id, reason=reason, expected_revision=job.revision)
        self.require_job(receipt)
        if not receipt.cancel_requested and receipt.status != "cancelled":
            raise RuntimeError("Child Work cancellation was not confirmed")
        return receipt
