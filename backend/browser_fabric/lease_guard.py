from __future__ import annotations

import base64
from collections import Counter
from contextlib import contextmanager
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import stat
import threading

from .models import BrowserUnavailable


_BAD = "Cannot verify the saved cloud browser session. Check the original profile and credential."
_gate = threading.RLock()
_in_use = Counter()


def _linked(info):
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 0x400)


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError(_BAD)
    return result


def receipt(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return {}
    try:
        if _linked(info) or not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > 4096:
            raise ValueError(_BAD)
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(path, flags), "rb") as stream:
            if not os.path.samestat(info, os.fstat(stream.fileno())):
                raise ValueError(_BAD)
            data = stream.read(4097)
        if len(data) > 4096:
            raise ValueError(_BAD)
        row = json.loads(data.decode("utf-8"), object_pairs_hook=_unique)
        if not isinstance(row, dict) or row.keys() - {"provider", "id", "state", "proof"}:
            raise ValueError(_BAD)
        if not isinstance(row.get("provider"), str) or not row["provider"]:
            raise ValueError(_BAD)
        state = row.get("state")
        if state not in ("active", "creating", "unknown", "closed"):
            raise ValueError(_BAD)
        if "id" in row and not re.fullmatch(r"[a-zA-Z0-9_-]{1,256}", row["id"]):
            raise ValueError(_BAD)
        if "proof" in row and not re.fullmatch(r"[a-zA-Z0-9_-]{43}", row["proof"]):
            raise ValueError(_BAD)
        if state == "active" and "id" not in row or state == "creating" and "id" in row:
            raise ValueError(_BAD)
        if state in ("creating", "closed") and "proof" in row:
            raise ValueError(_BAD)
        if state == "unknown" and ("id" in row) != ("proof" in row):
            raise ValueError(_BAD)
        return row
    except (ValueError, TypeError, UnicodeError, RecursionError) as exc:
        raise BrowserUnavailable(_BAD) from exc


def verify(row, provider, directory, project, origin, credential):
    if not row:
        return
    if row["provider"] != provider:
        raise BrowserUnavailable(_BAD)
    if "proof" not in row:
        return
    if (credential.base_url or origin).rstrip("/") != origin:
        raise BrowserUnavailable(_BAD)
    fields = ("variant1.browser.lease.v1", origin, directory.name,
              project if provider == "browserbase" else "",
              "active" if row["state"] == "active" else "release", row["id"])
    if not all(isinstance(value, str) and "\0" not in value for value in fields):
        raise BrowserUnavailable(_BAD)
    digest = hmac.new(credential.secret.encode(), "\0".join(fields).encode(), hashlib.sha256).digest()
    proof = base64.urlsafe_b64encode(digest).rstrip(b"=").decode()
    if not hmac.compare_digest(row["proof"], proof):
        raise BrowserUnavailable(_BAD)


def _ids(root, pattern, remaining):
    try:
        info = root.lstat()
    except FileNotFoundError:
        return
    if _linked(info) or not stat.S_ISDIR(info.st_mode):
        raise BrowserUnavailable(_BAD)
    with os.scandir(root) as entries:
        for entry in entries:
            if next(remaining, None) is None:
                raise BrowserUnavailable(_BAD)
            if re.fullmatch(pattern, entry.name):
                info = entry.stat(follow_symlinks=False)
                if _linked(info) or not stat.S_ISDIR(info.st_mode):
                    raise BrowserUnavailable(_BAD)
                yield Path(entry.path)


def _profiles(root):
    remaining = iter(range(8192))
    yield from _ids(root, r"profile_[0-9a-f]{32}", remaining)
    for chat in _ids(root / "native", r"[0-9a-f]{64}", remaining):
        yield from _ids(chat / "profiles", r"[0-9a-f]{64}", remaining)


@contextmanager
def using(path, provider):
    scope = path.parent.parent, provider
    with _gate:
        _in_use[scope] += 1
    try:
        yield
    finally:
        with _gate:
            _in_use[scope] -= 1
            if not _in_use[scope]:
                del _in_use[scope]


@contextmanager
def editable(host):
    from .cloud import PROVIDERS

    with _gate:
        try:
            root = Path(host.require_runtime().browser.profile_root)
            if not root.is_absolute():
                raise BrowserUnavailable(_BAD)
            idle = {name for name in PROVIDERS if not _in_use[root, name]}
            for directory in _profiles(root):
                current = receipt(directory / "cloud-lease.json")
                if current:
                    if current["provider"] not in PROVIDERS:
                        raise BrowserUnavailable(_BAD)
                    if current["state"] != "closed":
                        idle.discard(current["provider"])
        except (AttributeError, OSError, RuntimeError, TypeError, ValueError, BrowserUnavailable):
            idle = set()
        yield idle
