"""SQLite authority for VARIANT-1's immutable conversation DAG."""

from __future__ import annotations

from contextlib import contextmanager
import json
import hashlib
import os
import re
import sqlite3
import time
import uuid
from typing import Any, Iterator, Mapping

from execution_hosts.storage_ownership import checked_database_path
from core_invariants import (
    canonical_json,
    sqlite_read_connection,
    sqlite_unit_of_work,
    sqlite_wal_connection,
    sqlite_writer_lock,
    strict_json_value,
)
from .models import (
    EDGE_KINDS,
    BranchRecord,
    ConversationConflict,
    ConversationNode,
    ConversationNotFound,
    ConversationRecord,
    ConversationTombstoned,
    InvalidConversationGraph,
    SearchHit,
)
from .projection import ANCESTRY_SQL, display_excerpt, display_origin_text, history_order, rows_for_ids, search_terms


SCHEMA_VERSION = 2
_MAX_JSON_BYTES = 8 * 1024 * 1024
def _backend_root() -> str:
    return os.path.abspath(os.path.join(os.path.dirname(__file__), os.pardir))


def default_conversation_path(*, data_dir: str | None = None) -> str:
    if data_dir:
        root = os.path.abspath(data_dir)
    else:
        app_root = os.path.abspath(
            os.environ.get("VARIANT1_DATA_DIR") or _backend_root()
        )
        root = os.path.join(app_root, "data")
    return os.path.abspath(
        os.environ.get("VARIANT1_CONVERSATION_DB")
        or os.path.join(root, "conversations", "conversations.sqlite3")
    )


def _new_id(prefix: str) -> str:
    return f"{prefix}_{uuid.uuid4().hex}"


def _text(value: Any, field: str, *, required: bool = False, limit: int = 2000) -> str:
    result = str(value or "").strip()
    if required and not result:
        raise ValueError(f"{field} is required")
    if len(result) > limit:
        raise ValueError(f"{field} exceeds {limit} characters")
    if "\x00" in result:
        raise ValueError(f"{field} contains a NUL character")
    return result


def _json_value(value: Any, *, path: str = "$") -> Any:
    return strict_json_value(value, path=path)


def _json(value: Any) -> str:
    encoded = canonical_json(_json_value(value))
    if len(encoded.encode("utf-8")) > _MAX_JSON_BYTES:
        raise ValueError("conversation inline JSON is too large; use a content reference")
    return encoded


def _load_json(value: str | None, *, expected: type, field: str) -> Any:
    try:
        parsed = json.loads(value or ("{}" if expected is dict else "[]"))
    except Exception as exc:
        raise InvalidConversationGraph(f"invalid JSON in {field}: {exc}") from exc
    if not isinstance(parsed, expected):
        raise InvalidConversationGraph(
            f"{field} must contain a {expected.__name__}"
        )
    return parsed


def _content_preview(content: Any, limit: int = 500) -> str:
    if isinstance(content, str):
        text = content
    elif isinstance(content, Mapping):
        text = str(content.get("text") or content.get("content") or "")
        if not text:
            text = json.dumps(_json_value(content), ensure_ascii=False)
    else:
        text = json.dumps(_json_value(content), ensure_ascii=False)
    text = " ".join(text.split())
    return text[:limit]


class ConversationRepository:
    def __init__(self, path: str | None = None, *, data_dir: str | None = None) -> None:
        if path and data_dir:
            raise ValueError("pass either path or data_dir, not both")
        self.path = checked_database_path(os.path.abspath(path or default_conversation_path(data_dir=data_dir)), create_parent=True)
        self._lock = sqlite_writer_lock(self.path)
        self.fts_enabled = False
        self._initialize()

    def _connect(self) -> sqlite3.Connection:
        return sqlite_wal_connection(checked_database_path(self.path))

    @contextmanager
    def _write(self) -> Iterator[sqlite3.Connection]:
        with sqlite_unit_of_work(
            self._connect, self._lock, fault_name="conversation.before_commit"
        ) as conn:
            yield conn

    @contextmanager
    def _read(self) -> Iterator[sqlite3.Connection]:
        with sqlite_read_connection(self._connect) as conn:
            yield conn

    def _initialize(self) -> None:
        with self._lock:
            conn = self._connect()
            try:
                conn.executescript(
                    """
                    CREATE TABLE IF NOT EXISTS conversation_schema_migration (
                        version INTEGER PRIMARY KEY,
                        applied_at REAL NOT NULL,
                        description TEXT NOT NULL DEFAULT ''
                    );

                    CREATE TABLE IF NOT EXISTS conversation (
                        conversation_id TEXT PRIMARY KEY,
                        title TEXT NOT NULL,
                        default_branch_id TEXT NOT NULL DEFAULT '',
                        pinned INTEGER NOT NULL DEFAULT 0,
                        archived INTEGER NOT NULL DEFAULT 0,
                        version INTEGER NOT NULL DEFAULT 1,
                        created_at REAL NOT NULL,
                        updated_at REAL NOT NULL,
                        tombstoned_at REAL
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_list
                        ON conversation(tombstoned_at, pinned DESC, updated_at DESC);

                    CREATE TABLE IF NOT EXISTS conversation_branch (
                        branch_id TEXT PRIMARY KEY,
                        conversation_id TEXT NOT NULL,
                        name TEXT NOT NULL,
                        base_node_id TEXT NOT NULL DEFAULT '',
                        head_node_id TEXT NOT NULL DEFAULT '',
                        parent_branch_id TEXT NOT NULL DEFAULT '',
                        runtime_chat_id TEXT NOT NULL DEFAULT '',
                        runtime_thread_id TEXT NOT NULL DEFAULT '',
                        runtime_run_id TEXT NOT NULL DEFAULT '',
                        runtime_fork_mode TEXT NOT NULL DEFAULT 'fresh'
                            CHECK(runtime_fork_mode IN ('pending','snapshot','fresh')),
                        runtime_fork_reason TEXT NOT NULL DEFAULT '',
                        version INTEGER NOT NULL DEFAULT 1,
                        created_at REAL NOT NULL,
                        updated_at REAL NOT NULL,
                        tombstoned_at REAL,
                        FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_branch_list
                        ON conversation_branch(conversation_id, tombstoned_at, created_at);

                    CREATE TABLE IF NOT EXISTS conversation_node (
                        node_id TEXT PRIMARY KEY,
                        conversation_id TEXT NOT NULL,
                        role TEXT NOT NULL,
                        content_json TEXT NOT NULL,
                        content_text TEXT NOT NULL DEFAULT '',
                        content_ref TEXT NOT NULL DEFAULT '',
                        preview TEXT NOT NULL DEFAULT '',
                        metadata_json TEXT NOT NULL DEFAULT '{}',
                        turn_id TEXT NOT NULL DEFAULT '',
                        created_at REAL NOT NULL,
                        FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_node_time
                        ON conversation_node(conversation_id, created_at, node_id);

                    CREATE TABLE IF NOT EXISTS conversation_edge (
                        edge_id TEXT PRIMARY KEY,
                        conversation_id TEXT NOT NULL,
                        from_node_id TEXT,
                        to_node_id TEXT NOT NULL,
                        kind TEXT NOT NULL
                            CHECK(kind IN ('continuation','fork','merge','edit','replay')),
                        metadata_json TEXT NOT NULL DEFAULT '{}',
                        created_at REAL NOT NULL,
                        FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
                        FOREIGN KEY(from_node_id) REFERENCES conversation_node(node_id),
                        FOREIGN KEY(to_node_id) REFERENCES conversation_node(node_id),
                        UNIQUE(from_node_id, to_node_id, kind)
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_edge_to
                        ON conversation_edge(conversation_id, to_node_id, created_at);

                    CREATE INDEX IF NOT EXISTS idx_assistant_node_run
                        ON conversation_node(conversation_id, json_extract(metadata_json, '$.run_id'))
                        WHERE role='assistant';

                    CREATE TABLE IF NOT EXISTS conversation_turn (
                        turn_id TEXT PRIMARY KEY,
                        conversation_id TEXT NOT NULL,
                        branch_id TEXT NOT NULL,
                        user_node_id TEXT NOT NULL DEFAULT '',
                        assistant_node_id TEXT NOT NULL DEFAULT '',
                        run_id TEXT NOT NULL DEFAULT '',
                        receipt_json TEXT NOT NULL DEFAULT '{}',
                        status TEXT NOT NULL,
                        version INTEGER NOT NULL DEFAULT 1,
                        created_at REAL NOT NULL,
                        updated_at REAL NOT NULL,
                        FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
                        FOREIGN KEY(branch_id) REFERENCES conversation_branch(branch_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_turn_branch
                        ON conversation_turn(branch_id, created_at, turn_id);

                    CREATE TABLE IF NOT EXISTS conversation_reflog (
                        reflog_id TEXT PRIMARY KEY,
                        conversation_id TEXT NOT NULL,
                        branch_id TEXT NOT NULL,
                        old_head_node_id TEXT NOT NULL DEFAULT '',
                        new_head_node_id TEXT NOT NULL DEFAULT '',
                        operation TEXT NOT NULL,
                        actor TEXT NOT NULL,
                        metadata_json TEXT NOT NULL DEFAULT '{}',
                        created_at REAL NOT NULL,
                        FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
                        FOREIGN KEY(branch_id) REFERENCES conversation_branch(branch_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_conversation_reflog_branch
                        ON conversation_reflog(branch_id, created_at DESC);

                    CREATE TRIGGER IF NOT EXISTS trg_conversation_node_no_update
                    BEFORE UPDATE ON conversation_node BEGIN
                        SELECT RAISE(ABORT, 'conversation_node is immutable');
                    END;
                    CREATE TRIGGER IF NOT EXISTS trg_conversation_node_no_delete
                    BEFORE DELETE ON conversation_node BEGIN
                        SELECT RAISE(ABORT, 'conversation_node is immutable');
                    END;
                    CREATE TRIGGER IF NOT EXISTS trg_conversation_edge_no_update
                    BEFORE UPDATE ON conversation_edge BEGIN
                        SELECT RAISE(ABORT, 'conversation_edge is immutable');
                    END;
                    CREATE TRIGGER IF NOT EXISTS trg_conversation_edge_no_delete
                    BEFORE DELETE ON conversation_edge BEGIN
                        SELECT RAISE(ABORT, 'conversation_edge is immutable');
                    END;
                    CREATE TRIGGER IF NOT EXISTS trg_conversation_reflog_no_update
                    BEFORE UPDATE ON conversation_reflog BEGIN
                        SELECT RAISE(ABORT, 'conversation_reflog is append-only');
                    END;
                    CREATE TRIGGER IF NOT EXISTS trg_conversation_reflog_no_delete
                    BEFORE DELETE ON conversation_reflog BEGIN
                        SELECT RAISE(ABORT, 'conversation_reflog is append-only');
                    END;
                    """
                )
                conn.execute(
                    "INSERT OR IGNORE INTO conversation_schema_migration"
                    "(version, applied_at, description) VALUES (?, ?, ?)",
                    (SCHEMA_VERSION, time.time(), "canonical SQL conversation DAG"),
                )
                columns = {
                    str(row["name"])
                    for row in conn.execute("PRAGMA table_info(conversation_branch)").fetchall()
                }
                if "runtime_chat_id" not in columns:
                    conn.execute(
                        "ALTER TABLE conversation_branch ADD COLUMN "
                        "runtime_chat_id TEXT NOT NULL DEFAULT ''"
                    )
                conn.execute(
                    "UPDATE conversation_branch SET runtime_chat_id='chat:' || branch_id "
                    "WHERE runtime_chat_id=''"
                )
                conn.execute(
                    "CREATE UNIQUE INDEX IF NOT EXISTS uq_conversation_branch_runtime_chat "
                    "ON conversation_branch(runtime_chat_id) WHERE runtime_chat_id <> ''"
                )
                try:
                    conn.execute(
                        "CREATE VIRTUAL TABLE IF NOT EXISTS conversation_node_fts "
                        "USING fts5(node_id UNINDEXED, conversation_id UNINDEXED, "
                        "role UNINDEXED, content, preview, tokenize='unicode61')"
                    )
                    self.fts_enabled = True
                except sqlite3.OperationalError:
                    self.fts_enabled = False
            finally:
                conn.close()

    @staticmethod
    def _conversation(row: sqlite3.Row | None) -> ConversationRecord | None:
        if row is None:
            return None
        return ConversationRecord(
            conversation_id=str(row["conversation_id"]),
            title=str(row["title"]),
            default_branch_id=str(row["default_branch_id"] or ""),
            pinned=bool(row["pinned"]), archived=bool(row["archived"]),
            version=int(row["version"]), created_at=float(row["created_at"]),
            updated_at=float(row["updated_at"]),
            tombstoned_at=float(row["tombstoned_at"] or 0),
        )

    @staticmethod
    def _branch(row: sqlite3.Row | None) -> BranchRecord | None:
        if row is None:
            return None
        return BranchRecord(
            branch_id=str(row["branch_id"]),
            conversation_id=str(row["conversation_id"]),
            name=str(row["name"]), base_node_id=str(row["base_node_id"] or ""),
            head_node_id=str(row["head_node_id"] or ""),
            parent_branch_id=str(row["parent_branch_id"] or ""),
            runtime_chat_id=str(row["runtime_chat_id"] or ""),
            runtime_thread_id=str(row["runtime_thread_id"] or ""),
            runtime_run_id=str(row["runtime_run_id"] or ""),
            runtime_fork_mode=str(row["runtime_fork_mode"]),
            runtime_fork_reason=str(row["runtime_fork_reason"] or ""),
            version=int(row["version"]), created_at=float(row["created_at"]),
            updated_at=float(row["updated_at"]),
            tombstoned_at=float(row["tombstoned_at"] or 0),
        )

    @staticmethod
    def _node(row: sqlite3.Row | None) -> ConversationNode | None:
        if row is None:
            return None
        return ConversationNode(
            node_id=str(row["node_id"]), conversation_id=str(row["conversation_id"]),
            role=str(row["role"]),
            content=json.loads(str(row["content_json"])),
            content_ref=str(row["content_ref"] or ""), preview=str(row["preview"] or ""),
            metadata=_load_json(row["metadata_json"], expected=dict, field="node.metadata"),
            turn_id=str(row["turn_id"] or ""), created_at=float(row["created_at"]),
        )

    def create_conversation(
        self,
        title: str,
        *,
        conversation_id: str = "",
        branch_name: str = "Main",
        created_at: float | None = None,
    ) -> ConversationRecord:
        now = float(created_at if created_at is not None else time.time())
        explicit_identity = bool(str(conversation_id or "").strip())
        cid = _text(conversation_id, "conversation_id", limit=512) or _new_id("conv")
        bid = (
            "branch_" + hashlib.sha256(
                f"{cid}\0{str(branch_name or 'Main')}".encode("utf-8")
            ).hexdigest()[:32]
            if explicit_identity else _new_id("branch")
        )
        clean_title = _text(title, "title", required=True, limit=500)
        clean_branch_name = _text(
            branch_name, "branch name", required=True, limit=240
        )
        with self._write() as conn:
            if explicit_identity:
                prior = conn.execute(
                    "SELECT * FROM conversation WHERE conversation_id=?", (cid,)
                ).fetchone()
                if prior is not None:
                    existing = self._conversation(prior)
                    branch = conn.execute(
                        "SELECT name FROM conversation_branch WHERE branch_id=?",
                        (str(prior["default_branch_id"]),),
                    ).fetchone()
                    if (
                        existing is None
                        or existing.deleted
                        or existing.title != clean_title
                        or branch is None
                        or str(branch["name"]) != clean_branch_name
                    ):
                        raise ConversationConflict(
                            "conversation request identity conflicts with existing content"
                        )
                    return existing
            conn.execute(
                "INSERT INTO conversation(conversation_id, title, "
                "default_branch_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                (cid, clean_title, bid, now, now),
            )
            conn.execute(
                "INSERT INTO conversation_branch(branch_id, conversation_id, name, "
                "runtime_chat_id, runtime_thread_id, runtime_run_id, runtime_fork_mode, "
                "created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'fresh', ?, ?)",
                (bid, cid, clean_branch_name,
                 f"chat:{bid}",
                 f"conversation:{cid}:branch:{bid}", f"run:{bid}", now, now),
            )
            self._reflog_tx(conn, cid, bid, "", "", "branch.created", "system", {})
            return self._conversation(conn.execute(
                "SELECT * FROM conversation WHERE conversation_id=?", (cid,)
            ).fetchone())  # type: ignore[return-value]

    def get_conversation(
        self, conversation_id: str, *, include_deleted: bool = False
    ) -> ConversationRecord | None:
        sql = "SELECT * FROM conversation WHERE conversation_id=?"
        if not include_deleted:
            sql += " AND tombstoned_at IS NULL"
        with self._read() as conn:
            return self._conversation(conn.execute(sql, (str(conversation_id),)).fetchone())

    def require_conversation(self, conversation_id: str) -> ConversationRecord:
        record = self.get_conversation(conversation_id, include_deleted=True)
        if record is None:
            raise ConversationNotFound(f"unknown conversation: {conversation_id}")
        if record.deleted:
            raise ConversationTombstoned(f"conversation is deleted: {conversation_id}")
        return record

    def list_conversations(
        self, *, include_archived: bool = True, include_deleted: bool = False,
        limit: int | None = 200,
    ) -> list[ConversationRecord]:
        clauses = [] if include_deleted else ["tombstoned_at IS NULL"]
        params: list[Any] = []
        if not include_archived:
            clauses.append("archived=0")
        sql = "SELECT * FROM conversation"
        if clauses:
            sql += " WHERE " + " AND ".join(clauses)
        sql += " ORDER BY pinned DESC, updated_at DESC, conversation_id"
        if limit is not None:
            sql += " LIMIT ?"
            params.append(min(5000, max(1, int(limit))))
        with self._read() as conn:
            return [self._conversation(row) for row in conn.execute(sql, tuple(params)).fetchall()]

    def update_conversation(
        self, conversation_id: str, *, expected_version: int,
        title: str | None = None, pinned: bool | None = None,
        archived: bool | None = None,
    ) -> ConversationRecord:
        updates = []
        params: list[Any] = []
        if title is not None:
            updates.append("title=?"); params.append(_text(title, "title", required=True, limit=500))
        if pinned is not None:
            updates.append("pinned=?"); params.append(int(bool(pinned)))
        if archived is not None:
            updates.append("archived=?"); params.append(int(bool(archived)))
        if not updates:
            return self.require_conversation(conversation_id)
        now = time.time()
        with self._write() as conn:
            updates.extend(["version=version+1", "updated_at=?"]); params.append(now)
            params.extend([str(conversation_id), int(expected_version)])
            changed = conn.execute(
                "UPDATE conversation SET " + ",".join(updates)
                + " WHERE conversation_id=? AND version=? AND tombstoned_at IS NULL",
                tuple(params),
            )
            if changed.rowcount != 1:
                self._raise_conversation_cas(conn, conversation_id, expected_version)
            return self._conversation(conn.execute(
                "SELECT * FROM conversation WHERE conversation_id=?", (conversation_id,)
            ).fetchone())  # type: ignore[return-value]

    def tombstone_conversation(
        self, conversation_id: str, *, expected_version: int
    ) -> ConversationRecord:
        now = time.time()
        with self._write() as conn:
            changed = conn.execute(
                "UPDATE conversation SET tombstoned_at=?, version=version+1, updated_at=? "
                "WHERE conversation_id=? AND version=? AND tombstoned_at IS NULL",
                (now, now, str(conversation_id), int(expected_version)),
            )
            if changed.rowcount != 1:
                self._raise_conversation_cas(conn, conversation_id, expected_version)
            conn.execute(
                "UPDATE conversation_branch SET tombstoned_at=COALESCE(tombstoned_at, ?), "
                "version=version+1, updated_at=? WHERE conversation_id=?",
                (now, now, str(conversation_id)),
            )
            return self._conversation(conn.execute(
                "SELECT * FROM conversation WHERE conversation_id=?", (conversation_id,)
            ).fetchone())  # type: ignore[return-value]

    @staticmethod
    def _raise_conversation_cas(
        conn: sqlite3.Connection, conversation_id: str, expected: int
    ) -> None:
        row = conn.execute(
            "SELECT version, tombstoned_at FROM conversation WHERE conversation_id=?",
            (str(conversation_id),),
        ).fetchone()
        if row is None:
            raise ConversationNotFound(f"unknown conversation: {conversation_id}")
        if row["tombstoned_at"] is not None:
            raise ConversationTombstoned(f"conversation is deleted: {conversation_id}")
        raise ConversationConflict(
            f"conversation version changed ({int(row['version'])} != {int(expected)})"
        )

    @staticmethod
    def _raise_branch_cas(
        conn: sqlite3.Connection, branch_id: str, expected: int
    ) -> None:
        row = conn.execute(
            "SELECT version, tombstoned_at FROM conversation_branch WHERE branch_id=?",
            (str(branch_id),),
        ).fetchone()
        if row is None:
            raise ConversationNotFound(f"unknown branch: {branch_id}")
        if row["tombstoned_at"] is not None:
            raise ConversationTombstoned(f"branch is deleted: {branch_id}")
        raise ConversationConflict(
            f"branch version changed ({int(row['version'])} != {int(expected)})"
        )

    @staticmethod
    def _reflog_tx(
        conn: sqlite3.Connection,
        conversation_id: str,
        branch_id: str,
        old_head: str,
        new_head: str,
        operation: str,
        actor: str,
        metadata: Mapping[str, Any],
        *,
        created_at: float | None = None,
    ) -> str:
        rid = _new_id("reflog")
        conn.execute(
            "INSERT INTO conversation_reflog(reflog_id, conversation_id, branch_id, "
            "old_head_node_id, new_head_node_id, operation, actor, metadata_json, created_at) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (rid, conversation_id, branch_id, old_head, new_head,
             _text(operation, "operation", required=True, limit=120),
             _text(actor, "actor", required=True, limit=240), _json(metadata),
             float(created_at if created_at is not None else time.time())),
        )
        return rid

    def get_branch(
        self, branch_id: str, *, include_deleted: bool = False
    ) -> BranchRecord | None:
        sql = "SELECT * FROM conversation_branch WHERE branch_id=?"
        if not include_deleted:
            sql += " AND tombstoned_at IS NULL"
        with self._read() as conn:
            return self._branch(conn.execute(sql, (str(branch_id),)).fetchone())

    def require_branch(self, branch_id: str) -> BranchRecord:
        branch = self.get_branch(branch_id, include_deleted=True)
        if branch is None:
            raise ConversationNotFound(f"unknown branch: {branch_id}")
        if branch.deleted:
            raise ConversationTombstoned(f"branch is deleted: {branch_id}")
        self.require_conversation(branch.conversation_id)
        return branch

    def list_branches(
        self, conversation_id: str, *, include_deleted: bool = False
    ) -> list[BranchRecord]:
        sql = "SELECT * FROM conversation_branch WHERE conversation_id=?"
        if not include_deleted:
            sql += " AND tombstoned_at IS NULL"
        sql += " ORDER BY created_at, branch_id"
        with self._read() as conn:
            return [self._branch(row) for row in conn.execute(
                sql, (str(conversation_id),)
            ).fetchall()]

    def tombstone_branch(
        self, branch_id: str, *, expected_version: int, actor: str = "system"
    ) -> BranchRecord:
        now = time.time()
        with self._write() as conn:
            branch = self._branch(conn.execute(
                "SELECT * FROM conversation_branch WHERE branch_id=?", (branch_id,)
            ).fetchone())
            if branch is None:
                raise ConversationNotFound(f"unknown branch: {branch_id}")
            conv = self._conversation(conn.execute(
                "SELECT * FROM conversation WHERE conversation_id=?", (branch.conversation_id,)
            ).fetchone())
            if conv and conv.default_branch_id == branch_id:
                raise ConversationConflict("the default branch cannot be deleted")
            changed = conn.execute(
                "UPDATE conversation_branch SET tombstoned_at=?, version=version+1, updated_at=? "
                "WHERE branch_id=? AND version=? AND tombstoned_at IS NULL",
                (now, now, branch_id, int(expected_version)),
            )
            if changed.rowcount != 1:
                self._raise_branch_cas(conn, branch_id, expected_version)
            self._reflog_tx(conn, branch.conversation_id, branch_id,
                            branch.head_node_id, branch.head_node_id,
                            "branch.tombstoned", actor, {}, created_at=now)
            return self._branch(conn.execute(
                "SELECT * FROM conversation_branch WHERE branch_id=?", (branch_id,)
            ).fetchone())  # type: ignore[return-value]

    def _insert_node_tx(
        self, conn: sqlite3.Connection, *, conversation_id: str, role: str,
        content: Any, content_ref: str, metadata: Mapping[str, Any], turn_id: str,
        created_at: float, node_id: str = "",
    ) -> str:
        nid = _text(node_id, "node_id", limit=512) or _new_id("node")
        role_text = _text(role, "role", required=True, limit=80)
        encoded = _json(content)
        preview = _content_preview(content)
        content_text = content if isinstance(content, str) else preview
        conn.execute(
            "INSERT INTO conversation_node(node_id, conversation_id, role, content_json, "
            "content_text, content_ref, preview, metadata_json, turn_id, created_at) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (nid, conversation_id, role_text, encoded, str(content_text),
             _text(content_ref, "content_ref", limit=4000), preview,
             _json(metadata), turn_id, created_at),
        )
        if self.fts_enabled:
            try:
                conn.execute(
                    "INSERT INTO conversation_node_fts(node_id, conversation_id, role, content, preview) "
                    "VALUES (?, ?, ?, ?, ?)",
                    (nid, conversation_id, role_text, str(content_text), preview),
                )
            except sqlite3.OperationalError:
                self.fts_enabled = False
        return nid

    @staticmethod
    def _insert_edge_tx(
        conn: sqlite3.Connection, *, conversation_id: str, from_node_id: str,
        to_node_id: str, kind: str, metadata: Mapping[str, Any], created_at: float,
    ) -> str:
        if kind not in EDGE_KINDS:
            raise ValueError(f"invalid edge kind: {kind}")
        eid = _new_id("edge")
        conn.execute(
            "INSERT INTO conversation_edge(edge_id, conversation_id, from_node_id, "
            "to_node_id, kind, metadata_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            (eid, conversation_id, from_node_id or None, to_node_id,
             kind, _json(metadata), created_at),
        )
        return eid

    @staticmethod
    def _is_reachable_tx(
        conn: sqlite3.Connection,
        conversation_id: str,
        branch_head_node_id: str,
        target_node_id: str,
    ) -> bool:
        """Check one node against the private transcript ancestry chain."""

        head = str(branch_head_node_id or "")
        target = str(target_node_id or "")
        if not head or not target:
            return False
        row = conn.execute(
            ANCESTRY_SQL + "SELECT 1 FROM ancestry WHERE node_id=? LIMIT 1",
            (head, str(conversation_id), target),
        ).fetchone()
        return row is not None

    def history_nodes(
        self, branch_id: str, *, head_node_id: str = "", limit: int = 5000, display_only: bool = False,
    ) -> list[ConversationNode]:
        branch = self.require_branch(branch_id)
        head = str(head_node_id or branch.head_node_id)
        if not head:
            return []
        with self._read() as conn:
            if head != branch.head_node_id and not self._is_reachable_tx(conn, branch.conversation_id, branch.head_node_id, head):
                raise InvalidConversationGraph(f"node {head!r} is not in branch ancestry")
            ordered = history_order(conn, branch.conversation_id, head, display_only=display_only)
            ids = ordered[-min(20000, max(1, limit)):]
            return [self._node(row) for row in rows_for_ids(conn, branch.conversation_id, ids, full=True)]

    def last_assistant_node_id(self, branch: BranchRecord, run_id: str) -> str:
        head = branch.head_node_id
        if not head:
            return ""
        cid = branch.conversation_id
        match = "conversation_id=? AND role='assistant'"
        args = [cid]
        if run_id:
            match += " AND json_extract(metadata_json, '$.run_id')=?"
            args.append(run_id)
        with self._read() as conn:
            if conn.execute(f"SELECT 1 FROM conversation_node WHERE node_id=? AND {match}",
                            (head, *args)).fetchone():
                return head
            candidates = {row[0] for row in conn.execute(
                f"SELECT node_id FROM conversation_node WHERE {match}", args)}
            if len(candidates) == 1:
                node_id = candidates.pop()
                return node_id if self._is_reachable_tx(conn, cid, head, node_id) else ""
            if candidates:
                # Forks can inherit nodes and clocks can move backwards. Select by graph order.
                ordered = history_order(conn, cid, head, display_only=True)
                return next((node for node in reversed(ordered) if node in candidates), "")
        return ""

    @staticmethod
    def _fts_expression(tokens):
        return " AND ".join('"' + token + '"*' for token in tokens)

    def history_match_offset(self, conn, cid, node_id, query):
        if not query:
            return 0
        tokens = search_terms(query)
        if self.fts_enabled and tokens:
            marker = uuid.uuid4().hex
            begin, end, omitted = ("[" + marker + tag + "]" for tag in ("B", "E", "O"))
            try:
                row = conn.execute(
                    "SELECT snippet(conversation_node_fts,3,?,?,?,25) FROM conversation_node_fts "
                    "WHERE conversation_node_fts MATCH ? AND conversation_id=? AND node_id=?",
                    (begin, end, omitted, self._fts_expression(tokens), cid, node_id),
                ).fetchone()
            except sqlite3.OperationalError:
                row = None
            if row:
                snippet = row[0].removeprefix(omitted).removesuffix(omitted)
                before, found, rest = snippet.partition(begin)
                if found:
                    plain = before + rest.replace(begin, "").replace(end, "")
                    pos = conn.execute("SELECT instr(content_text,?) FROM conversation_node "
                                       "WHERE conversation_id=? AND node_id=?", (plain, cid, node_id)).fetchone()[0]
                    if pos:
                        return max(0, pos - 1 + len(before) - 160)
        return conn.execute("SELECT max(0,instr(lower(content_text), lower(?))-161) "
                            "FROM conversation_node WHERE conversation_id=? AND node_id=?",
                            (query, cid, node_id)).fetchone()[0]

    def _message_matches(self, conn, query, tokens, pattern, visible, owner):
        select = (
            "SELECT n.conversation_id,n.node_id,n.role,n.created_at,c.title,c.default_branch_id,t.branch_id,"
            "CASE WHEN json_type(n.metadata_json,'$.origin')='object' THEN json_extract(n.metadata_json,'$.origin') END AS origin,"
            "CASE WHEN json_type(n.metadata_json,'$.peer_display')='object' THEN json_extract(n.metadata_json,'$.peer_display') END AS peer,")
        joins = (" JOIN conversation c ON c.conversation_id=n.conversation_id "
                 "LEFT JOIN conversation_turn t ON t.turn_id=n.turn_id ")
        scope = ()
        rank = "bm25(conversation_node_fts)"
        if owner is not None:
            visible += f" AND n.conversation_id=? AND n.node_id IN ({ANCESTRY_SQL}SELECT node_id FROM ancestry)"
            scope = (owner["conversation_id"], owner["head_node_id"], owner["conversation_id"])
            rank = "0.0"
        if self.fts_enabled and tokens:
            expression = self._fts_expression(tokens)
            indexed = (" AND f.conversation_id=n.conversation_id AND f.role=n.role"
                       " AND f.content=n.content_text AND f.preview=n.preview" if owner is not None else "")
            try:
                return conn.execute(
                    select + "substr(snippet(conversation_node_fts,3,'','','…',25),1,500) AS preview,"
                    f"{rank} AS rank FROM conversation_node_fts f "
                    "JOIN conversation_node n ON n.node_id=f.node_id " + joins
                    + f"WHERE conversation_node_fts MATCH ? AND {visible}{indexed} AND n.role IN ('user','assistant') "
                    "ORDER BY rank,n.created_at DESC,n.node_id", (expression, *scope))
            except sqlite3.OperationalError:
                self.fts_enabled = False
        return conn.execute(
            select + "substr(n.content_text,max(1,instr(lower(n.content_text),lower(?))-80),320) AS preview,"
            "0 AS rank FROM conversation_node n " + joins + f"WHERE {visible} AND n.role IN ('user','assistant') "
            "AND (n.content_text LIKE ? ESCAPE '\\' OR n.preview LIKE ? ESCAPE '\\') "
            "ORDER BY n.created_at DESC,n.node_id", (query, *scope, pattern, pattern))

    def search(
        self, query: str, *, limit: int = 50, include_archived: bool = False, resolve_peer=None,
        pinned_chat_id: str | None = None,
    ) -> list[SearchHit]:
        from functools import lru_cache

        query = _text(query, "query", required=True, limit=1000)
        cap = min(500, max(1, int(limit)))
        tokens = search_terms(query)
        pattern = "%" + query.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_") + "%"
        visible = "c.tombstoned_at IS NULL" + ("" if include_archived else " AND c.archived=0")
        with self._read() as conn:
            conn.execute("BEGIN")
            owner = None
            if pinned_chat_id is not None:
                owner = conn.execute(
                    "SELECT branch_id,runtime_chat_id,conversation_id,head_node_id FROM conversation_branch "
                    "WHERE runtime_chat_id=? AND runtime_chat_id<>'' AND branch_id<>'' AND tombstoned_at IS NULL",
                    (pinned_chat_id,)).fetchone()
                if owner is None:
                    return []
            titles = conn.execute(
                "SELECT c.conversation_id,c.title,c.updated_at,b.branch_id,b.runtime_chat_id FROM conversation c "
                "JOIN conversation_branch b ON b.branch_id=coalesce(?,c.default_branch_id) "
                "AND b.conversation_id=c.conversation_id "
                f"WHERE {visible} AND b.tombstoned_at IS NULL AND c.title LIKE ? ESCAPE '\\' "
                "ORDER BY c.updated_at DESC,c.conversation_id LIMIT ?",
                (owner["branch_id"] if owner is not None else None, pattern, cap)).fetchall()

            @lru_cache(maxsize=32)
            def branches(cid):
                return conn.execute("SELECT branch_id,runtime_chat_id,head_node_id FROM conversation_branch "
                    "WHERE conversation_id=? AND tombstoned_at IS NULL ORDER BY branch_id", (cid,)).fetchall()

            @lru_cache(maxsize=4)
            def reachable(cid, head):
                return {r[0] for r in conn.execute(ANCESTRY_SQL + "SELECT node_id FROM ancestry", (head, cid))}

            hits = []
            for row in self._message_matches(conn, query, tokens, pattern, visible, owner):
                cid, node = row["conversation_id"], row["node_id"]
                special = display_origin_text(row["role"], json.loads(row["origin"] or "null"),
                                              json.loads(row["peer"] or "null"), resolve_peer)
                if special is not None:
                    words = tokens[:20] if self.fts_enabled and tokens else [query]
                    if not all(word.casefold() in special.casefold() for word in words):
                        continue
                choices = [owner] if owner is not None else sorted(
                    branches(cid), key=lambda b: (b["branch_id"] != row["branch_id"],
                                                  b["branch_id"] != row["default_branch_id"]))
                for branch in choices:
                    head = branch["head_node_id"]
                    if owner is not None or node == head or node in reachable(cid, head):
                        hits.append(SearchHit(
                            conversation_id=cid, branch_id=branch["branch_id"], session_id=branch["runtime_chat_id"],
                            node_id=node, title=row["title"], role=row["role"], created_at=row["created_at"],
                            preview=display_excerpt(special, query, 500, terms=words)[0] if special is not None else row["preview"],
                            score=-float(row["rank"] or 0)))
                        break
                if len(hits) == cap:
                    break
        matched = {hit.conversation_id for hit in hits}
        title_only = [SearchHit(conversation_id=r["conversation_id"], branch_id=r["branch_id"],
                      session_id=r["runtime_chat_id"], title=r["title"], preview=r["title"], created_at=r["updated_at"])
                      for r in titles if r["conversation_id"] not in matched]
        return (title_only + hits)[:cap]

__all__ = ["ConversationRepository", "SCHEMA_VERSION", "default_conversation_path"]
