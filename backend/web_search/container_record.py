from __future__ import annotations

import os
from pathlib import Path
import re
import stat


class SearxngError(RuntimeError):
    """Managed SearXNG is unavailable or failed to start."""


_INVALID = "The managed container ownership record could not be verified."


def _linked(info: os.stat_result) -> bool:
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 0x400)


def _private(info: os.stat_result) -> bool:
    return (stat.S_ISREG(info.st_mode) and not _linked(info)
            and info.st_nlink == 1 and 64 <= info.st_size <= 66)


def _read(path: Path, entry: os.stat_result) -> str:
    if not _private(entry):
        raise SearxngError(_INVALID)
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        opened = os.fstat(stream.fileno())
        if not _private(opened) or not os.path.samestat(entry, opened):
            raise SearxngError(_INVALID)
        value = stream.read(67)
        current = path.lstat()
        if not _private(current) or not os.path.samestat(current, opened):
            raise SearxngError(_INVALID)
    match = re.fullmatch(rb"([0-9a-f]{64})(?:\r?\n)?", value)
    if match is None:
        raise SearxngError(_INVALID)
    return match[1].decode("ascii")


def record(directory: Path) -> tuple[str, str] | None:
    found = None
    try:
        for parent in (directory.parent.parent, directory.parent, directory):
            try:
                info = parent.lstat()
            except FileNotFoundError:
                return None
            if _linked(info) or not stat.S_ISDIR(info.st_mode):
                raise SearxngError(_INVALID)
        for name in ("docker", "podman"):
            path = directory / (name + ".cid")
            try:
                entry = path.lstat()
            except FileNotFoundError:
                continue
            if found is not None:
                raise SearxngError(_INVALID)
            found = (name, _read(path, entry))
    except OSError as exc:
        raise SearxngError(_INVALID) from exc
    return found
