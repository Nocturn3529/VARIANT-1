from __future__ import annotations

import asyncio
from contextlib import contextmanager
import threading
import time

from work_fabric.jobs import JobResult, UnknownJobEffect


NOTICE = "The previous runtime change is unconfirmed. Check the installation before trying again."


class InstallPublication:
    def __init__(self):
        self.closed = threading.Event()
        self._gate = threading.Lock()
        self._changed = False

    @contextmanager
    def publish(self):
        with self._gate:
            if self.closed.is_set():
                raise asyncio.CancelledError
            yield
            self._changed = True

    def mark_activation(self):
        self._changed = True

    async def finish(self, execution, progress, error=None):
        self.closed.set()
        if execution is None:
            return None
        if self._gate.acquire(blocking=False):
            changed = self._changed
            self._gate.release()
            if not changed:
                return None
        task = asyncio.create_task(asyncio.to_thread(self._settle, execution, progress, error))
        while not task.done():
            try:
                await asyncio.shield(task)
            except asyncio.CancelledError:
                execution.request_local_cancellation()
        return task.result()

    def _settle(self, execution, progress, error):
        with self._gate:
            if not self._changed:
                return None
        progress = dict(progress, finished_at=time.time())
        if execution.job.job_id != progress["id"]:
            raise UnknownJobEffect(NOTICE)
        try:
            if error is not None:
                if not isinstance(error, asyncio.CancelledError) and not execution.cancellation_requested():
                    return None
            else:
                done = dict(progress, status="done", step="Complete", progress=100)
                execution.commit_result(lambda _: JobResult(progress=done))
                return done
        except (asyncio.CancelledError, Exception):
            pass
        uncertain = dict(progress, status="error", error=NOTICE, step=NOTICE, outcome_unconfirmed=True)
        try:
            execution.job = execution.service.repository.finish_job(
                progress["id"], status="unknown_effect", progress=uncertain, error=NOTICE,
                lease_owner=execution.lease_owner, lease_epoch=execution.lease_epoch,
            )
        except Exception as exc:
            raise UnknownJobEffect(NOTICE) from exc
        return uncertain
