"""Lifetime ownership of kernel scratch and cell-evidence storage.

OS locks are authoritative and are never unlinked during reclaim. PID identity
is additional evidence for old generations/admissions, not a lock substitute.
"""
from __future__ import annotations

import json
import math
import os
import time
from contextlib import suppress
from pathlib import Path
from typing import Any, BinaryIO

from execution_hosts.storage_ownership import (
    check_database, check_storage_directory, check_storage_file, lock_storage_file,
)

from .contracts import KernelUnavailable


OWNER_SCHEMA = "variant1.kernel-owner.v1"
_LIVE_OWNERS: set["KernelStorageOwnership"] = set()


def process_identity(instance_id: str) -> dict[str, Any]:
    import psutil

    return {"schema": OWNER_SCHEMA, "instance_id": str(instance_id),
            "pid": os.getpid(), "created_at": psutil.Process().create_time()}


def owner_state(owner: Any) -> str:
    """Return live/dead/unknown, preserving inaccessible or unattributed data."""
    import psutil

    if not isinstance(owner, dict) or owner.get("schema") != OWNER_SCHEMA:
        return "unknown"
    pid, created = owner.get("pid"), owner.get("created_at")
    if (isinstance(pid, bool) or not isinstance(pid, int) or pid <= 0
            or isinstance(created, bool) or not isinstance(created, (int, float))
            or not math.isfinite(float(created)) or not float(created) > 0):
        return "unknown"
    try:
        process = psutil.Process(pid)
        if abs(process.create_time() - float(created)) > .001:
            return "dead"
        return "dead" if process.status() == psutil.STATUS_ZOMBIE else "live"
    except psutil.NoSuchProcess:
        return "dead"
    except (psutil.Error, OSError):
        return "unknown"


class KernelStorageOwnership:
    def __init__(self, root: str, ledger_path: str, instance_id: str, *, restrict):
        self.identity = process_identity(instance_id)
        self.prior_instances: set[str] = set()
        self._streams: dict[BinaryIO, Path] = {}
        try:
            scratch = Path(root).absolute()
            if os.path.lexists(scratch):
                scratch = check_storage_directory(scratch, create=False)
            ledger = check_database(Path(ledger_path).absolute())
            locks = {
                check_storage_file(Path(str(entry) + ".owner.lock"), create_parent=True)[0]
                for entry in (scratch, ledger)
            }
            for path in sorted(locks):
                stream = os.fdopen(lock_storage_file(path), "r+b", buffering=0)
                self._streams[stream] = path
                restrict(str(path))
                stream.seek(1)
                prior_raw = stream.read(8192)
                try:
                    prior = json.loads(prior_raw) if prior_raw else {}
                except (ValueError, UnicodeError):
                    prior = {}
                if (isinstance(prior, dict) and prior.get("schema") == OWNER_SCHEMA
                        and prior.get("instance_id") and (prior.get("state") == "released"
                        or owner_state(prior) == "dead")):
                    self.prior_instances.add(str(prior["instance_id"]))
                self._write(path, stream, {**self.identity, "state": "owned", "acquired_at": time.time()})
            self.scratch = check_storage_directory(scratch)
            self._scratch_identity = self.scratch.stat()
            _LIVE_OWNERS.add(self)
        except (OSError, ValueError) as exc:
            self.close()
            raise KernelUnavailable("Kernel storage is already owned or inaccessible") from exc
        except BaseException:
            self.close()
            raise

    def checked_scratch(self) -> Path:
        try:
            root = check_storage_directory(self.scratch, create=False)
            if not os.path.samestat(root.stat(), self._scratch_identity):
                raise ValueError("scratch changed")
            return root
        except (OSError, ValueError) as exc:
            raise KernelUnavailable("Kernel storage changed or is inaccessible") from exc

    @staticmethod
    def _write(path: Path, stream, document: dict) -> None:
        _, info = check_storage_file(path)
        if info is None or not os.path.samestat(info, os.fstat(stream.fileno())):
            raise ValueError("Kernel storage lock changed")
        stream.seek(0)
        payload = b"\0" + json.dumps(document, sort_keys=True, separators=(",", ":")).encode("utf-8")
        written = stream.write(payload)
        if written != len(payload):
            raise OSError("Incomplete kernel-owner metadata write")
        stream.truncate()
        os.fsync(stream.fileno())

    def close(self) -> None:
        for stream, path in reversed(self._streams.items()):
            with suppress(Exception):
                self._write(path, stream, {**self.identity, "state": "released", "released_at": time.time()})
            stream.close()
        self._streams.clear()
        _LIVE_OWNERS.discard(self)
