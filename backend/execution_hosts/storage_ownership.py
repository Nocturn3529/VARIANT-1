from __future__ import annotations

from contextlib import closing, suppress
import os
from pathlib import Path
import re
import sqlite3
import stat
import sys
import threading


def _check_directory(path: Path) -> None:
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError("Unsafe storage directory")


def check_storage_directory(path: Path, *, create: bool = True) -> Path:
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("Host storage requires an absolute path without traversal")
    if sys.platform == "darwin" and path.parts[1:2] in (("tmp",), ("var",), ("etc",)):
        path = Path("/private", *path.parts[1:])
    cursor = Path(path.anchor)
    for part in path.parts[1:]:
        if os.name == "nt" and (":" in part or part.endswith((" ", "."))):
            raise ValueError("Invalid storage directory")
        cursor /= part
        if create:
            with suppress(FileExistsError):
                cursor.mkdir(mode=0o700)
        _check_directory(cursor)
    return path


def _wal_removed(path: Path, database: Path, before: os.stat_result) -> bool:
    _, current = check_storage_file(database)
    if current is None or not os.path.samestat(before, current):
        return False
    try:
        path.lstat()
    except FileNotFoundError:
        return True
    return False


def _regular(
    path: Path, *, wal_owner: tuple[Path, os.stat_result] | None = None,
) -> os.stat_result | None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    if stat.S_ISREG(info.st_mode) and not getattr(info, "st_file_attributes", 0) & 0x400:
        if info.st_nlink == 1:
            return info
        if info.st_nlink == 0 and wal_owner is not None and _wal_removed(path, *wal_owner):
            return None
    raise ValueError("Expected a private regular storage file")


def check_storage_file(path: Path, *, create_parent: bool = False) -> tuple[Path, os.stat_result | None]:
    if (not path.name or path.name == ".."
            or os.name == "nt" and (":" in path.name or path.name.endswith((" ", ".")))):
        raise ValueError("Invalid storage filename")
    path = check_storage_directory(path.parent, create=create_parent) / path.name
    return path, _regular(path)


def check_database(path: Path, *, create_parent: bool = True) -> Path:
    suffixes = ("-wal", "-shm", "-journal")
    if (not path.name or path.name.lower().endswith((*suffixes, ".owner.lock"))
            or os.name == "nt" and (":" in path.name or path.name.endswith((" ", ".")))):
        raise ValueError("Invalid database filename")
    path, main = check_storage_file(path, create_parent=create_parent)
    for suffix in suffixes:
        owner = (path, main) if main is not None and suffix in ("-wal", "-shm") else None
        if _regular(Path(str(path) + suffix), wal_owner=owner) is not None and main is None:
            raise ValueError("Orphaned SQLite sidecar")
    return path


def checked_database_path(path: str, *, create_parent: bool = False) -> str:
    if path == ":memory:":
        return path
    return str(check_database(Path(path).absolute(), create_parent=create_parent))


def lock_storage_file(path: Path) -> int:
    _regular(path)
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    fd = os.open(path, flags, 0o600)
    try:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        info = _regular(path)
        if info is None or not os.path.samestat(os.fstat(fd), info):
            raise ValueError("Host storage lock changed")
        return fd
    except BaseException:
        os.close(fd)
        raise


def _key(path: Path) -> str:
    key = os.path.normcase(str(path))
    return key.removeprefix("\\\\?\\") if os.name == "nt" else key


def _validate(path: Path, managed: Path | None = None) -> None:
    if _regular(path) is None:
        return
    uri_path = path
    if os.name == "nt" and str(path).startswith("\\\\?\\"):
        local = Path(str(path)[4:])
        if not local.is_absolute() or not local.samefile(path):
            raise ValueError("Cannot verify the local storage path")
        uri_path = local
    with closing(sqlite3.connect(uri_path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        tables = {name for name, in db.execute(
            "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'"
        )}
        if not tables:
            return
        required = ({"execution_terminal", "execution_process", "execution_output_chunk",
                     "execution_output_segment", "execution_event"} if managed is None else
                    {"coding_schema_migration", "coding_repository", "coding_worktree",
                     "coding_operation", "coding_review", "coding_review_file",
                     "coding_review_finding", "coding_check_run", "coding_event"})
        if not required.issubset(tables):
            raise ValueError("Incompatible host database")
        if managed is not None:
            for repo, identity, root in db.execute(
                "SELECT repository_id,worktree_id,root FROM coding_worktree WHERE state<>'retired'"
            ):
                if (not all(re.fullmatch(r"[a-z][a-z0-9_]{2,80}", name) for name in (repo, identity))
                        or _key(managed / repo / identity) != _key(Path(root))):
                    raise ValueError("Configured root conflicts with existing worktrees")
                with suppress(FileNotFoundError):
                    _check_directory(managed / repo)
                    _check_directory(managed / repo / identity)


class StorageOwnership:
    def __init__(self, execution: str, coding: str, managed_root: str):
        databases = (check_database(Path(execution)), check_database(Path(coding)))
        managed = check_storage_directory(Path(managed_root))
        if databases[0] == databases[1] or any(p.is_relative_to(managed) for p in databases):
            raise ValueError("Execution, coding and managed worktree storage must be separate")
        self.execution, self.coding = map(str, databases)
        self.managed_root = str(managed)
        self._fds: list[int] = []
        self._lock = threading.Lock()
        try:
            for path in databases:
                self._fds.append(lock_storage_file(Path(str(path) + ".owner.lock")))
            self._fds.append(lock_storage_file(managed / ".variant1.owner.lock"))
            _validate(databases[0])
            _validate(databases[1], managed)
        except BaseException:
            self.close()
            raise

    def close(self) -> None:
        with self._lock:
            while self._fds:
                fd = self._fds.pop()
                if os.name != "nt":
                    import fcntl
                    with suppress(OSError):
                        fcntl.flock(fd, fcntl.LOCK_UN)
                os.close(fd)
