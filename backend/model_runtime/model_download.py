"""Identity and exact file ownership for published model downloads."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path, PurePosixPath


MANIFEST = 'variant1-download.json'


def file_path(value):
    text = str(value or "")
    path = PurePosixPath(text)
    if (not text or path.is_absolute() or any(part in {"", ".", ".."} for part in text.split('/'))
            or any(char in text for char in '\\:\x00') or not text.lower().endswith('.gguf')):
        raise ValueError("Choose a repository-relative GGUF file.")
    return text


def download_id(repo, revision, paths):
    return hashlib.sha256(json.dumps([repo, revision, paths]).encode()).hexdigest()[:24]


def read_manifest(directory: Path, identity: str) -> dict:
    """A folder name binds the exact set of repository files at publication."""
    manifest = directory / MANIFEST
    if directory.is_symlink() or directory.is_junction() or manifest.is_symlink() or not manifest.is_file():
        return {}
    try:
        data = json.loads(manifest.read_text(encoding='utf-8'))
        if not isinstance(data, dict) or not isinstance(data.get('paths'), list):
            return {}
        paths = [file_path(name) for name in data['paths']]
        if (not paths or paths != data['paths'] or not isinstance(data.get('projector', ''), str)
                or (data.get('projector') and data['projector'] not in paths)):
            return {}
        if download_id(data['repo'], data['revision'], paths) != identity:
            return {}
        return data
    except (OSError, KeyError, ValueError):
        return {}


def model_source(path: Path, library: Path) -> dict:
    if not path.is_relative_to(library):
        return {}
    relative = path.relative_to(library)
    if len(relative.parts) < 2:
        return {}
    root = library / relative.parts[0]
    data = read_manifest(root, root.name)
    return data if path.relative_to(root).as_posix() in data.get('paths', ()) else {}


def verify_withdrawal(directory: Path, identity: str, source: dict) -> None:
    """Refuse unknown entries, including symlinks and empty user directories."""
    if not source or read_manifest(directory, identity) != source:
        raise ValueError('Download manifest changed. Refresh the installed models.')
    files = {Path(name) for name in source['paths']} | {Path(MANIFEST)}
    folders = {parent for path in files for parent in path.parents}
    unexpected = []
    pending = [directory]
    while pending:
        for path in pending.pop().iterdir():
            rel = path.relative_to(directory)
            if not path.is_symlink() and not path.is_junction():
                if rel in folders and path.is_dir():
                    pending.append(path)
                    continue
                if rel in files and path.is_file():
                    continue
            unexpected.append(rel.as_posix())
    if unexpected:
        raise ValueError('Move these unexpected entries before deleting this model: '
                         + ', '.join(sorted(unexpected)[:10]))


def remove_download(directory: Path, source: dict) -> None:
    """Never recursively delete entries that arrived after the final check."""
    files = [directory / name for name in source['paths']] + [directory / MANIFEST]
    for path in files:
        path.unlink(missing_ok=True)
    folders = {parent for path in files for parent in path.parents if parent.is_relative_to(directory)}
    for folder in sorted(folders, key=lambda p: len(p.parts), reverse=True):
        if folder.exists():
            folder.rmdir()
