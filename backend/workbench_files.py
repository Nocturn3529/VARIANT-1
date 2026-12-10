"""Native filesystem operations for the Electron file workbench."""

import ctypes
import errno
import os
import stat
import sys
import uuid
from pathlib import Path


def _rename_exclusive(source: Path, target: Path) -> None:
    if sys.platform == "win32":
        # MoveFileExW without MOVEFILE_REPLACE_EXISTING.
        os.rename(source, target)
        return
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == "darwin":
        result = libc.renamex_np(os.fsencode(source), os.fsencode(target), 4)  # RENAME_EXCL
    elif sys.platform.startswith("linux") and hasattr(libc, "renameat2"):
        at_fdcwd = -100
        result = libc.renameat2(at_fdcwd, os.fsencode(source), at_fdcwd, os.fsencode(target), 1)  # RENAME_NOREPLACE
    else:
        raise OSError(errno.ENOTSUP, "Exclusive rename is unavailable on this platform.")
    if result:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code), str(target))


def rename(source: Path, target: Path) -> None:
    try:
        occupied = target.lstat()
    except FileNotFoundError:
        _rename_exclusive(source, target)
        return

    # Some filesystems permit a no-op rename between separate hard links.
    # A spelling change must refer to precisely one directory entry.
    names = os.listdir(source.parent)
    if not os.path.samestat(source.lstat(), occupied) or source.name not in names or target.name in names:
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), str(target))
    try:
        _rename_exclusive(source, target)
    except FileExistsError:
        # A case-insensitive volume can reject a spelling change to the same entry.
        temporary = source.with_name(f".variant1-rename-{uuid.uuid4()}")
        _rename_exclusive(source, temporary)
        try:
            _rename_exclusive(temporary, target)
        except OSError:
            try:
                _rename_exclusive(temporary, source)
            except OSError as rollback:
                raise OSError(f"Could not restore the original name. The original is at {temporary}.") from rollback
            raise


def _attributes(fd: int) -> dict[str, bytes]:
    return {name: os.getxattr(fd, name) for name in os.listxattr(fd)}


def preserve_linux_metadata(source: Path, target: Path) -> None:
    # Work on opened inodes. The editor also rechecks source identity and ctime
    # before publishing the staged file.
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(source, flags), "rb") as src, os.fdopen(os.open(target, flags), "rb") as dst:
        old, new = os.fstat(src.fileno()), os.fstat(dst.fileno())
        attrs = _attributes(src.fileno())
        if old.st_mode & (stat.S_ISUID | stat.S_ISGID) or {"security.capability", "security.ima", "security.evm"} & attrs.keys():
            raise OSError("Use a system editor for this file's privileged or signed metadata.")
        fd = dst.fileno()
        if (old.st_uid, old.st_gid) != (new.st_uid, new.st_gid):
            os.fchown(fd, old.st_uid, old.st_gid)
        os.fchmod(fd, stat.S_IMODE(old.st_mode))
        staged = _attributes(fd)
        for name in staged.keys() - attrs.keys():
            os.removexattr(fd, name)
        for name, value in attrs.items():
            if staged.get(name) != value:
                os.setxattr(fd, name, value)
        after = os.fstat(fd)
        if (old.st_uid, old.st_gid, old.st_mode) != (after.st_uid, after.st_gid, after.st_mode) or attrs != _attributes(fd):
            raise OSError("Ownership, permissions, or extended attributes changed.")


def main(args: list[str]) -> int:
    if len(args) != 3:
        return 2
    operation, source, target = args
    try:
        if operation == "rename":
            rename(Path(source), Path(target))
        elif operation == "metadata" and sys.platform.startswith("linux"):
            preserve_linux_metadata(Path(source), Path(target))
        else:
            return 2
    except FileExistsError:
        print("destination_exists", file=sys.stderr)
        return 1
    except OSError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    return 0
