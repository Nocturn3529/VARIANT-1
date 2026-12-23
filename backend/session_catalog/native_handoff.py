from __future__ import annotations

from contextlib import closing
from dataclasses import dataclass, field
from pathlib import Path
import hashlib
import hmac
import secrets
import re
import sqlite3
import stat
import time
from typing import Any

from capability_broker import CapabilityRef
from execution_hosts.storage_ownership import checked_database_path
from core_invariants import canonical_digest, sqlite_session_connection
from session_runtime.repository import chat_id_value

from .catalog import CatalogError, MountConflict
from .profiles import (
    ACTION_SURFACE, CHAT_GRAPH_REVISION, DISCLOSURE_PROFILE, DISCLOSURE_REVISION,
    IPYTHON_SCHEMA_REVISION,
)


_BLOCKED = (
    "The native host cleared this chat's tool catalog. Close its kernel and "
    "confirm a structural rebase before using Python tools."
)
_INVALID = "Cannot verify the native catalog handoff. Check the profile with the native host closed."
_REASON = "native_clear_acknowledged"
_REVIEW_KEY = secrets.token_bytes(32)
_ENROLL = "Review the Python tools for this native chat before continuing."
RETIRED = "retired_by_native_clear"


@dataclass(frozen=True)
class Witness:
    stamp: str
    nonce: str
    enrollment: str = ""


def _witness(row: sqlite3.Row) -> Witness:
    stamp, nonce = row["stamp"], row["clear_nonce"]
    if (not isinstance(stamp, str) or not re.fullmatch("[0-9a-f]{64}", stamp)
            or not isinstance(nonce, str) or not re.fullmatch("[0-9a-f]{32}", nonce)):
        raise CatalogError(_INVALID)
    return Witness(stamp, nonce)


def _file(path: Path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & 0x400):
        raise CatalogError(_INVALID)
    return info


def _read_peer(path: str, chat_id: str) -> Witness | None:
    peer = Path(path).with_name("kernel-mounts.sqlite3")
    main = _file(peer)
    wal = _file(Path(str(peer) + "-wal"))
    shm = _file(Path(str(peer) + "-shm"))
    journal = _file(Path(str(peer) + "-journal"))
    if main is None:
        if wal or shm or journal:
            raise CatalogError(_INVALID)
        return None
    if journal and journal.st_size:
        raise CatalogError(_INVALID)
    use_wal = wal is not None and wal.st_size > 0
    if use_wal and not shm:
        raise CatalogError(_INVALID)
    uri = peer.as_uri() + ("?mode=ro" if use_wal else "?mode=ro&immutable=1")
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        db.row_factory = sqlite3.Row
        db.setlimit(sqlite3.SQLITE_LIMIT_LENGTH, 1024 * 1024)
        db.execute("PRAGMA trusted_schema=OFF")
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        table = db.execute(
            "SELECT type FROM sqlite_schema WHERE name='catalog_peer' COLLATE NOCASE"
        ).fetchone()
        if table is None:
            return None
        if table[0] != "table":
            raise CatalogError(_INVALID)
        rows = db.execute(
            "SELECT * FROM catalog_peer WHERE chat_id COLLATE BINARY=? LIMIT 2",
            (chat_id,),
        ).fetchall()
        if not rows:
            return None
        row = rows[0]
        if len(rows) != 1 or type(row["cleared"]) is not int or row["cleared"] not in (0, 1):
            raise CatalogError(_INVALID)
        if row["cleared"]:
            return _witness(row)
        blank = canonical_digest(["variant1.catalog-peer.v1", chat_id, "", "", 0, 0, False, 0])
        if row["stamp"] != blank or row["clear_nonce"] != "":
            return None
        if db.execute(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN "
            "('mounts','mutation_authority','catalog_retired_chat')"
        ).fetchone()[0] != 3:
            return None
        mounts = db.execute(
            "SELECT m.mount_revision,m.epoch,m.catalog_release_id,m.category_id,"
            "a.generation,a.write_enabled,a.authority_revision,a.overlay_revision "
            "FROM mounts m JOIN mutation_authority a ON a.chat_id COLLATE BINARY=m.chat_id "
            "WHERE m.chat_id COLLATE BINARY=? AND NOT EXISTS("
            "SELECT 1 FROM catalog_retired_chat WHERE chat_id=m.chat_id) LIMIT 2", (chat_id,),
        ).fetchall()
        if len(mounts) != 1:
            return None
        mount = list(mounts[0])
        if (not isinstance(mount[2], str) or not mount[2] or not isinstance(mount[3], str)
                or any(type(mount[i]) is not int or mount[i] < 0 for i in (0, 1, 4, 5, 6, 7))
                or mount[5] not in (0, 1)):
            raise CatalogError(_INVALID)
        return Witness(blank, "", canonical_digest(mount))


def _peer(path: str, chat_id: str) -> Witness | None:
    try:
        return _read_peer(path, chat_id)
    except (OSError, sqlite3.Error, IndexError, ValueError) as exc:
        raise CatalogError(_INVALID) from exc


def _confirmed(conn: sqlite3.Connection, chat: str) -> Witness | None:
    if not conn.execute(
        "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='astb_native_catalog_handoff'"
    ).fetchone():
        return None
    row = conn.execute(
        "SELECT * FROM astb_native_catalog_handoff WHERE chat_id=? ORDER BY mount_revision DESC LIMIT 1",
        (chat,),
    ).fetchone()
    if not row:
        return None
    if not conn.execute(
        "SELECT 1 FROM astb_chat_runtime r JOIN astb_mount_history h ON h.chat_id=r.chat_id "
        "WHERE r.chat_id=? AND r.lifecycle_state='active' AND h.reason=? AND h.category_id='' "
        "AND h.mount_revision=? AND h.catalog_release_id=? AND r.mount_revision>=h.mount_revision "
        "AND r.kernel_generation>=? AND r.mutation_authority_revision>=?",
        (chat, _REASON, row["mount_revision"], row["catalog_release_id"],
         row["kernel_generation"], row["authority_revision"]),
    ).fetchone():
        raise CatalogError(_INVALID)
    return _witness(row)


def _pending(conn: sqlite3.Connection, chat: str, witness: Witness | None) -> Witness | None:
    if witness is None or not witness.enrollment:
        return witness
    row = conn.execute("SELECT * FROM astb_chat_runtime WHERE chat_id=?", (chat,)).fetchone()
    if not row or row["catalog_release_id"]:
        return None
    expected = {
        "lifecycle_state": "active", "tombstoned_at": None, "creation_saga_state": "complete",
        "deletion_saga_state": "", "action_surface": ACTION_SURFACE, "trust_profile": "trusted-local.v1",
        "provider_tool_schema_revision": IPYTHON_SCHEMA_REVISION, "graph_revision": CHAT_GRAPH_REVISION,
        "disclosure_profile_id": DISCLOSURE_PROFILE, "disclosure_profile_revision": DISCLOSURE_REVISION,
        "catalog_release_id": "", "selected_category_id": "", "environment_digest": "",
        "discovery_state_ref": "", "kernel_generation": 0, "mount_revision": 0, "overlay_revision": 0,
        "mutation_write_enabled": 0, "mutation_authority_revision": 0,
        "mutation_authority_updated_at": 0, "mutation_authority_actor": "",
    }
    if (any(row[key] != expected_value for key, expected_value in expected.items())
            or row["continuation_state"] == "owner_tombstoned" or _confirmed(conn, chat)):
        raise CatalogError(_INVALID)
    if conn.execute(
        "SELECT 1 WHERE EXISTS(SELECT 1 FROM astb_mount_history WHERE chat_id=?1) "
        "OR EXISTS(SELECT 1 FROM astb_activation WHERE chat_id=?1) "
        "OR EXISTS(SELECT 1 FROM astb_slot_version WHERE chat_id=?1) "
        "OR EXISTS(SELECT 1 FROM mutation_draft WHERE chat_id=?1) "
        "OR EXISTS(SELECT 1 FROM mutation_probation WHERE chat_id=?1)", (chat,),
    ).fetchone():
        raise CatalogError(_INVALID)
    target = conn.execute(
        "SELECT release_id FROM session_catalog_pointer WHERE name='current'"
    ).fetchone()
    if not target or not target[0]:
        raise CatalogError(_INVALID)
    identity = canonical_digest([chat, witness.stamp, witness.enrollment, row["version"], target[0]])
    nonce = hmac.digest(_REVIEW_KEY, identity.encode(), "sha256").hex()[:32]
    return Witness(witness.stamp, nonce, witness.enrollment)


def require_current(path: str, chat_id: str, conn: sqlite3.Connection | None = None) -> str:
    chat = chat_id_value(chat_id)
    witness = _peer(path, chat)
    if witness is None:
        return ""
    if conn is None:
        with closing(sqlite_session_connection(checked_database_path(path))) as db:
            db.execute("BEGIN")
            witness = _pending(db, chat, witness)
            confirmed = _confirmed(db, chat)
    else:
        witness = _pending(conn, chat, witness)
        confirmed = _confirmed(conn, chat)
    if witness is not None and confirmed != witness:
        raise CatalogError(_ENROLL if witness.enrollment else _BLOCKED)
    return confirmed.nonce if confirmed else ""


def grant_epoch(path: str, chat_id: str) -> str:
    chat = chat_id_value(chat_id)
    with closing(sqlite_session_connection(checked_database_path(path))) as db:
        db.execute("BEGIN")
        confirmed = _confirmed(db, chat)
        pending = _pending(db, chat, _peer(path, chat))
        if pending and pending != confirmed:
            raise CatalogError(_ENROLL if pending.enrollment else _BLOCKED)
        return confirmed.nonce if confirmed else ""


def _stamp(row: sqlite3.Row, conn: sqlite3.Connection) -> str:
    fields = [
        "variant1.catalog-peer.v1", row["chat_id"], row["catalog_release_id"] or "",
        row["selected_category_id"] or "", row["mount_revision"] or 0,
        row["overlay_revision"] or 0, bool(row["mutation_write_enabled"]),
        row["mutation_authority_revision"] or 0,
    ]
    if conn.execute(
        "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='astb_activation'"
    ).fetchone():
        active = [list(entry) for entry in conn.execute(
            "SELECT slot_id,version,draft_id,activation_id FROM astb_activation "
            "WHERE chat_id=? COLLATE BINARY AND active=1 "
            "ORDER BY slot_id COLLATE BINARY,activation_id COLLATE BINARY",
            (row["chat_id"],),
        )]
        if active:
            fields.append(active)
    return canonical_digest(fields)


def status(path: str, chat_id: str) -> dict[str, Any]:
    chat = chat_id_value(chat_id)
    witness = _peer(path, chat)
    if witness is not None:
        with closing(sqlite_session_connection(checked_database_path(path))) as conn:
            conn.execute("BEGIN")
            witness = _pending(conn, chat, witness)
            if witness is not None and _confirmed(conn, chat) != witness:
                row = conn.execute("SELECT * FROM astb_chat_runtime WHERE chat_id=?", (chat,)).fetchone()
                return {
                    "required": True, "chat_id": chat, "clear_nonce": witness.nonce,
                    "catalog_release_id": row["catalog_release_id"] if row else "",
                    "runtime_version": row["version"] if row else 0,
                    "matches": row is not None and witness.stamp == _stamp(row, conn),
                }
    return {"required": False, "chat_id": chat}


def acknowledge(
    repository, chat: str, *, nonce: str, expected_release_id: str,
    version: int, target: str, environment_digest: str,
) -> dict[str, Any]:
    with repository._lock, closing(repository._connect()) as conn, conn:
        conn.execute("BEGIN IMMEDIATE")
        original = _peer(repository.path, chat)
        witness = _pending(conn, chat, original)
        if not witness or witness.nonce != nonce or _confirmed(conn, chat) == witness:
            raise MountConflict("native clear confirmation is stale")
        row = conn.execute("SELECT * FROM astb_chat_runtime WHERE chat_id=?", (chat,)).fetchone()
        if (not row or row["lifecycle_state"] != "active" or row["action_surface"] != ACTION_SURFACE
                or row["trust_profile"] != "trusted-local.v1"):
            raise CatalogError("native handoff requires an active trusted chat")
        if (row["catalog_release_id"] != expected_release_id or row["version"] != version
                or _stamp(row, conn) != witness.stamp):
            raise MountConflict("the Python catalog changed since the native clear")
        if not conn.execute(
            "SELECT 1 FROM session_catalog_release r JOIN session_catalog_pointer p "
            "ON p.release_id=r.release_id WHERE p.name='current' AND r.release_id=? AND r.status='active'",
            (target,),
        ).fetchone():
            raise CatalogError("native handoff target is unavailable")
        now = time.time()
        mount = int(row["mount_revision"] or 0) + 1
        authority = row["mutation_authority_revision"] + 1
        generation = row["kernel_generation"] + 1
        conn.execute(
            "CREATE TABLE IF NOT EXISTS astb_native_catalog_handoff("
            "chat_id TEXT NOT NULL,clear_nonce TEXT NOT NULL,stamp TEXT NOT NULL,"
            "catalog_release_id TEXT NOT NULL,mount_revision INTEGER NOT NULL,"
            "kernel_generation INTEGER NOT NULL,authority_revision INTEGER NOT NULL,"
            "created_at REAL NOT NULL,PRIMARY KEY(chat_id,clear_nonce),UNIQUE(chat_id,mount_revision))"
        )
        conn.execute("UPDATE astb_activation SET active=0 WHERE chat_id=? AND active=1", (chat,))
        conn.execute("UPDATE astb_slot_version SET status='garbage_collected' WHERE chat_id=?", (chat,))
        conn.execute("UPDATE mutation_draft SET status=? WHERE chat_id=?", (RETIRED, chat))
        conn.execute("UPDATE mutation_probation SET status=? WHERE chat_id=?", (RETIRED, chat))
        changed = conn.execute(
            "UPDATE astb_chat_runtime SET catalog_release_id=?,selected_category_id='',"
            "mount_revision=?,overlay_revision=0,discovery_state_ref='',environment_digest=?,"
            "kernel_generation=?,mutation_write_enabled=0,mutation_authority_revision=?,"
            "mutation_authority_actor=?,mutation_authority_updated_at=?,updated_at=?,version=version+1 "
            "WHERE chat_id=? AND catalog_release_id=? AND version=?",
            (target, mount, environment_digest, generation, authority, _REASON, now, now,
             chat, expected_release_id, version),
        )
        if changed.rowcount != 1:
            raise MountConflict("native clear changed during handoff")
        conn.execute(
            "INSERT INTO astb_mount_history(chat_id,mount_revision,catalog_release_id,"
            "category_id,reason,created_at) VALUES(?,?,?,'',?,?)",
            (chat, mount, target, _REASON, now),
        )
        conn.execute(
            "INSERT INTO astb_native_catalog_handoff(chat_id,clear_nonce,stamp,catalog_release_id,"
            "mount_revision,kernel_generation,authority_revision,created_at) VALUES(?,?,?,?,?,?,?,?)",
            (chat, nonce, witness.stamp, target, mount, generation, authority, now),
        )
        complete = conn.execute(
            "SELECT 1 FROM astb_chat_runtime r JOIN astb_native_catalog_handoff h "
            "ON h.chat_id=r.chat_id AND h.mount_revision=r.mount_revision "
            "AND h.catalog_release_id=r.catalog_release_id AND h.kernel_generation=r.kernel_generation "
            "AND h.authority_revision=r.mutation_authority_revision "
            "WHERE r.chat_id=? AND h.clear_nonce=? AND h.stamp=? AND r.catalog_release_id=? "
            "AND r.selected_category_id='' AND r.mount_revision=? AND r.overlay_revision=0 "
            "AND r.discovery_state_ref='' AND r.environment_digest=? AND r.kernel_generation=? "
            "AND r.mutation_write_enabled=0 AND r.mutation_authority_revision=? AND r.version=? "
            "AND r.action_surface=? AND r.trust_profile='trusted-local.v1' "
            "AND NOT EXISTS(SELECT 1 FROM astb_activation WHERE chat_id=r.chat_id AND active IS NOT 0) "
            "AND NOT EXISTS(SELECT 1 FROM astb_slot_version WHERE chat_id=r.chat_id AND status IS NOT 'garbage_collected') "
            "AND NOT EXISTS(SELECT 1 FROM mutation_draft WHERE chat_id=r.chat_id AND status IS NOT ?) "
            "AND NOT EXISTS(SELECT 1 FROM mutation_probation WHERE chat_id=r.chat_id AND status IS NOT ?)",
            (chat, nonce, witness.stamp, target, mount, environment_digest, generation,
             authority, version + 1, ACTION_SURFACE, RETIRED, RETIRED),
        ).fetchone()
        if (not complete or _confirmed(conn, chat) != Witness(witness.stamp, witness.nonce)
                or _peer(repository.path, chat) != original):
            raise MountConflict("native clear was not fully recorded")
        return {
            "changed": True, "chat_id": chat, "rebased_from": expected_release_id,
            "catalog_release_id": target, "mount_revision": mount,
            "kernel_generation": generation, "native_clear_acknowledged": True,
            "mutation_state_discarded": True,
        }


@dataclass(frozen=True)
class _FreshRef(CapabilityRef):
    epoch: str = field(default="", repr=False)

    @property
    def opaque_id(self) -> str:
        source = f"{self.epoch}\0{super().opaque_id}".encode()
        return "cap_" + hashlib.sha256(source).hexdigest()[:28]


def rotate_refs(document: dict, refs: dict[str, CapabilityRef], nonce: str) -> dict[str, CapabilityRef]:
    if not nonce:
        return refs
    rotated = {
        old: _FreshRef(**vars(ref), epoch=nonce) if ref.slot_id else ref
        for old, ref in refs.items()
    }
    for row in document["capabilities"]:
        row["ref_id"] = rotated[row["ref_id"]].opaque_id
    for group in ("mounted_objects", "python_apis"):
        for item in document[group].values():
            for method in item["methods"]:
                method["ref_id"] = rotated[method["ref_id"]].opaque_id
    document["retained_capability_ref_ids"] = sorted(
        rotated[key].opaque_id for key in document["retained_capability_ref_ids"]
    )
    return {ref.opaque_id: ref for ref in rotated.values()}
