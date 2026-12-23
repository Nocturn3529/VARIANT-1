"""Seed small, content-addressed blobs in a stopped, disposable profile."""

from contextlib import closing
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
import sqlite3
import time

from core_invariants import canonical_json_bytes


@dataclass(frozen=True)
class Artifact:
    ref: str
    sha256: str
    bytes: int
    media_type: str
    kind: str
    scope: str


class ContentAddressedArtifactStore:
    """Test writer for the historical object and grant tables. No service startup."""

    def __init__(self, root):
        self.root = Path(root)

    def put_json(self, body, *, kind, scope=""):
        return self.put_bytes(canonical_json_bytes(body), scope=scope, kind=kind,
                              media_type="application/json")

    def put_bytes(self, body, *, scope="", kind="capability_payload",
                  media_type="application/octet-stream"):
        digest = sha256(body).hexdigest()
        dest = self.root / digest[:2] / digest[2:4] / digest
        dest.parent.mkdir(parents=True, exist_ok=True)
        if dest.exists():
            assert dest.read_bytes() == body
        else:
            with dest.open("xb") as output:
                output.write(body)
        key = f"artifact://sha256/{digest}"
        row = (key, digest, len(body), media_type, kind, time.time())
        with closing(sqlite3.connect(self.root / "artifact-grants.sqlite3")) as db, db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS artifact_object (
                    ref TEXT PRIMARY KEY, sha256 TEXT NOT NULL UNIQUE, bytes INTEGER NOT NULL,
                    media_type TEXT NOT NULL, kind TEXT NOT NULL, created_at REAL NOT NULL);
                CREATE TABLE IF NOT EXISTS artifact_grant (
                    scope TEXT NOT NULL, ref TEXT NOT NULL, sha256 TEXT NOT NULL, bytes INTEGER NOT NULL,
                    media_type TEXT NOT NULL, kind TEXT NOT NULL, created_at REAL NOT NULL,
                    PRIMARY KEY(scope, ref));
                CREATE TABLE IF NOT EXISTS artifact_semantic_grant (
                    scope TEXT NOT NULL, ref TEXT NOT NULL, sha256 TEXT NOT NULL, bytes INTEGER NOT NULL,
                    media_type TEXT NOT NULL, kind TEXT NOT NULL, created_at REAL NOT NULL,
                    PRIMARY KEY(scope, ref, media_type, kind));
            """)
            db.execute("INSERT OR IGNORE INTO artifact_object VALUES (?,?,?,?,?,?)", row)
            if scope:
                db.execute("INSERT OR IGNORE INTO artifact_grant VALUES (?,?,?,?,?,?,?)", (scope, *row))
                db.execute("INSERT OR IGNORE INTO artifact_semantic_grant VALUES (?,?,?,?,?,?,?)", (scope, *row))
        return Artifact(*row[:-1], scope)

    def read_bytes_scoped(self, ref, scope):
        digest = ref.removeprefix("artifact://sha256/")
        assert len(digest) == 64 and all(char in "0123456789abcdef" for char in digest)
        with closing(sqlite3.connect(self.root / "artifact-grants.sqlite3")) as db:
            grant = db.execute("SELECT sha256, bytes FROM artifact_grant WHERE scope=? AND ref=?",
                               (scope, ref)).fetchone()
        data = (self.root / digest[:2] / digest[2:4] / digest).read_bytes()
        assert grant == (sha256(data).hexdigest(), len(data))
        assert grant[0] == digest
        return data
