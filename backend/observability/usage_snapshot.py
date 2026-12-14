"""Profile-local snapshots for the optional usage counters."""

from __future__ import annotations

from contextlib import suppress
import hashlib
import json
import math
import os
from pathlib import Path
from tempfile import NamedTemporaryFile
import threading

from execution_hosts.storage_ownership import check_storage_file


_MAX_BYTES = 64 * 1024 * 1024
_PUBLISH = threading.Lock()


def _read(path: Path) -> bytes | None:
    try:
        path, entry = check_storage_file(path)
    except FileNotFoundError:
        return None
    if entry is None:
        return None
    if entry.st_size > _MAX_BYTES:
        raise ValueError("Usage snapshot too large")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags | getattr(os, "O_BINARY", 0)), "rb") as source:
        opened = os.fstat(source.fileno())
        if opened.st_nlink != 1 or not os.path.samestat(opened, entry):
            raise ValueError("Usage file changed during open")
        raw = source.read(_MAX_BYTES + 1)
    if len(raw) != entry.st_size:
        raise ValueError("Usage file changed during read")
    return raw


def _object(pairs):
    row = dict(pairs)
    if len(row) != len(pairs):
        raise ValueError("Duplicate usage field")
    return row


def _number(text):
    value = float(text)
    if not math.isfinite(value):
        raise ValueError("Invalid usage number")
    return value


def _digest(raw):
    return None if raw is None else hashlib.sha256(raw).digest()


def _rows(entries, defaults):
    if not isinstance(entries, dict):
        raise ValueError("Invalid usage index")
    for row in entries.values():
        if not isinstance(row, dict):
            raise ValueError("Invalid usage entry")
        for field, value in row.items():
            if field not in defaults:
                continue
            expected = defaults[field]
            if isinstance(expected, (float, int)):
                if type(value) not in (float, int) or value < 0 or not math.isfinite(value):
                    raise ValueError("Invalid usage counter")
            elif not isinstance(value, type(expected)):
                raise ValueError("Invalid usage field")
    return entries.values()


class UsageSnapshot:
    def __init__(self, path, *, provider, model, hour):
        self.path = Path(path).absolute()
        raw = _read(self.path)
        self.before = _digest(raw)
        self.data = {"days": {}} if raw is None else json.loads(
            raw.decode("utf-8"), object_pairs_hook=_object, parse_constant=_number, parse_float=_number
        )
        if (not isinstance(self.data, dict)
                or type(self.data.get("version", 3)) is not int
                or not 0 <= self.data.get("version", 3) <= 3
                or not isinstance(self.data.get("days"), dict)
                or not isinstance(self.data.setdefault("limits", {}), dict)):
            raise ValueError("Unsupported usage snapshot")
        self.data["version"] = 3
        for day in _rows(self.data["days"], {}):
            for row in _rows(day.get("providers", {}), provider):
                _rows(row.get("models", {}), model)
            _rows(day.get("hours", {}), hour)

    def save(self):
        raw = json.dumps(self.data, allow_nan=False, separators=(",", ":")).encode("utf-8")
        if len(raw) > _MAX_BYTES:
            raise ValueError("Usage snapshot too large")
        path, _ = check_storage_file(self.path, create_parent=True)
        staged = NamedTemporaryFile(dir=path.parent, delete=False)
        temporary = Path(staged.name)
        try:
            with staged:
                staged.write(raw)
                staged.flush()
                os.fsync(staged.fileno())
                opened = os.fstat(staged.fileno())
            with _PUBLISH:
                _, entry = check_storage_file(temporary)
                if (entry is None or not os.path.samestat(opened, entry)
                        or _digest(_read(path)) != self.before):
                    raise ValueError("Usage snapshot changed")
                os.replace(temporary, path)
                self.before = _digest(raw)
        except BaseException:
            with suppress(FileNotFoundError):
                temporary.unlink()
            raise
