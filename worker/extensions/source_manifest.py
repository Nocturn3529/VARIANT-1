from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import stat
from typing import Any

_IGNORED = frozenset({".git", ".hg", ".svn", ".venv", "venv", "__pycache__", "node_modules", "dist", "build"})


class ExtensionManifestError(ValueError):
    pass


def _link(path: Path) -> bool:
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode):
        return True
    if getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400):
        return True
    return hasattr(os.path, "isjunction") and os.path.isjunction(path)


def source_manifest(root: str | Path) -> tuple[list[dict[str, Any]], str]:
    original = Path(root).absolute()
    if _link(original):
        raise ExtensionManifestError("extension source root is a link or reparse point")
    base = original.resolve()
    rows: list[dict[str, Any]] = []
    total = 0
    paths: list[Path] = []
    pending = [base]
    while pending:
        directory = pending.pop()
        with os.scandir(directory) as entries:
            children = sorted(entries, key=lambda item: item.name)
        for child in children:
            if child.name in _IGNORED:
                continue
            path = Path(child.path)
            if _link(path):
                raise ExtensionManifestError(
                    f"extension source contains a link or reparse point: "
                    f"{path.relative_to(base).as_posix()}"
                )
            if child.is_dir(follow_symlinks=False):
                pending.append(path)
            elif child.is_file(follow_symlinks=False):
                paths.append(path)
    for path in sorted(paths, key=lambda p: p.relative_to(base).as_posix()):
        relative = path.relative_to(base)
        data = path.read_bytes()
        total += len(data)
        if total > 64 * 1024 * 1024:
            raise ExtensionManifestError("extension source exceeds 64 MiB")
        rows.append({"path": relative.as_posix(), "sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)})
    if not rows:
        raise ExtensionManifestError("extension source is empty")
    payload = json.dumps(
        rows, ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":"),
    ).encode("utf-8")
    digest = hashlib.sha256(payload).hexdigest()
    return rows, digest
