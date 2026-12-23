"""Test-only readers for legacy downloads and cross-process settings locks."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path


@contextmanager
def locked_file(path):
    with Path(path).open("a+b") as stream:
        if not stream.tell():
            stream.write(b"0")
            stream.flush()
        stream.seek(0)
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def download_id(repo, revision, paths):
    return hashlib.sha256(json.dumps([repo, revision, paths]).encode()).hexdigest()[:24]


def read_manifest(directory, identity):
    manifest = directory / "variant1-download.json"
    if not manifest.is_file():
        return {}
    data = json.loads(manifest.read_bytes())
    assert download_id(data["repo"], data["revision"], data["paths"]) == identity
    return data
