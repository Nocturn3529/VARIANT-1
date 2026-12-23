import atexit
from contextlib import suppress
import os
from pathlib import Path
import stat
import sys


_WINDOW_FILES = frozenset({
    "backend.json", "desktop.lock", "desktop.window.lock", "desktop.client.lock", "desktop.ack.lock",
    *(f"desktop.{mode}.{slot}.lock" for mode in ("native", "trial", "python", "adapter")
      for slot in ("ready", "focus")),
})


def _check_database_location(data: Path, path: Path) -> None:
    for entry in (path, *path.parents):
        name = entry.name.casefold() if os.name == "nt" or sys.platform == "darwin" else entry.name
        if name in _WINDOW_FILES:
            owner = data.parent
        elif name in {".host-lifecycle.lock", ".host-writer.lock"}:
            owner = data
        else:
            continue
        with suppress(FileNotFoundError):
            if entry.parent.samefile(owner):
                raise ValueError("Database path reserved for profile ownership")


def _directory(path: Path) -> None:
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError("invalid profile directory")


def _regular(path: Path) -> os.stat_result:
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & 0x400):
        raise ValueError("invalid profile lock")
    return info


def _lock(path: Path, *, create: bool = True) -> int:
    with suppress(FileNotFoundError):
        _regular(path)
    flags = os.O_RDWR | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    if create:
        flags |= os.O_CREAT
    fd = os.open(path, flags, 0o600)
    try:
        if os.name == "nt":
            import msvcrt

            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if not os.path.samestat(os.fstat(fd), _regular(path)):
            raise ValueError("profile lock changed")
        return fd
    except BaseException:
        os.close(fd)
        raise


def _release(held: list[int], *, inherited: bool = False) -> None:
    while held:
        fd = held.pop()
        if not inherited and os.name != "nt":
            import fcntl

            with suppress(OSError):
                fcntl.flock(fd, fcntl.LOCK_UN)
        with suppress(OSError):
            os.close(fd)


def _check_legacy_owner(astb: Path) -> None:
    try:
        _directory(astb)
    except FileNotFoundError:
        return
    with suppress(FileNotFoundError):
        _directory(astb / "kernels")
    for name in ("kernel-cells.sqlite3.owner.lock", "kernels.owner.lock"):
        with suppress(FileNotFoundError):
            _release([_lock(astb / name, create=False)])


def _check_databases(data: Path) -> None:
    from chat_sessions.repository import default_conversation_path
    from execution_hosts.storage_ownership import check_database
    from work_fabric.repository import default_work_path

    agent = Path(os.environ.get("VARIANT1_AGENT_SNAPSHOT_DIR") or data / "agent")
    messaging = os.environ.get("VARIANT1_MESSAGING_CONFIG") or data.parent / "config" / "messaging.json"
    paths = (
        data / "astb" / "astb.sqlite3",
        Path(default_conversation_path(data_dir=str(data))),
        Path(default_work_path(data_dir=str(data))),
        Path(os.environ.get("VARIANT1_AGENT_SNAPSHOT_DB") or agent / "snapshots.sqlite3"),
        Path(os.environ.get("VARIANT1_DESKTOP_FABRIC_DB") or data / "desktop" / "desktop-fabric.sqlite3"),
        Path(os.path.splitext(os.path.abspath(messaging))[0] + ".sqlite3"),
        data / "astb" / "kernel-cells.sqlite3",
        data / "astb" / "artifacts" / "artifact-grants.sqlite3",
    )
    for path in paths:
        path = Path(os.path.abspath(path))
        _check_database_location(data, path)
        with suppress(FileNotFoundError):
            checked = check_database(path, create_parent=False)
            if os.name == "nt":
                _check_database_location(data, checked.resolve(strict=True))


def acquire(profile: str, *, adapter: bool) -> None:
    held = []
    try:
        root = Path(profile)
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        _directory(root)
        data = root.resolve(strict=True) / "data"
        data.mkdir(mode=0o700, exist_ok=True)
        _directory(data)
        if not adapter:
            held.append(_lock(data / ".host-lifecycle.lock"))
        held.append(_lock(data / ".host-writer.lock"))
        _check_legacy_owner(data / "astb")
    except (OSError, ValueError, RuntimeError):
        _release(held)
        raise SystemExit("An existing backend owns this profile or the profile lock is unavailable.") from None
    try:
        _check_databases(data)
    except (OSError, ValueError, RuntimeError):
        _release(held)
        raise SystemExit("A profile database or its recovery files could not be verified.") from None
    if hasattr(os, "register_at_fork"):
        os.register_at_fork(after_in_child=lambda: _release(held, inherited=True))
    atexit.register(_release, held)
