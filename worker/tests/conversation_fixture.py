"""Small, offline SQL fixture for linear conversations in disposable Rust host tests."""

from contextlib import closing, contextmanager
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import time
from uuid import uuid4


def open_sessions(root):
    return _Sessions(Path(root) / "conversations.sqlite3")


def _id(kind):
    return f"{kind}_{uuid4().hex}"


class _Sessions:
    def __init__(self, path):
        self.path = path
        if not path.exists():
            # Include the same append-only triggers, search index and constraints as the host.
            source = Path(__file__).resolve().parents[2] / "rust/host/src/sessions/schema.rs"
            schema = source.read_text(encoding="utf-8").split('const SCHEMA: &str = "\n', 1)[1].split('\n";', 1)[0]
            path.parent.mkdir(parents=True, exist_ok=True)
            with self._write() as db:
                db.executescript(schema)
                db.execute("INSERT INTO conversation_schema_migration VALUES(2,?,'fixture')", (time.time(),))

    @contextmanager
    def _write(self):
        assert not (self.path.parents[2] / "backend.json").exists()
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("PRAGMA foreign_keys=ON")
            yield db

    def _read(self):
        return closing(sqlite3.connect(self.path.resolve(strict=True).as_uri() + "?mode=ro", uri=True))

    def create_session(self, title="New chat"):
        cid, bid, now = _id("conv"), _id("branch"), time.time()
        chat = "chat:" + bid
        with self._write() as db:
            db.execute("""
                INSERT INTO conversation(conversation_id,title,default_branch_id,created_at,updated_at)
                VALUES(?,?,?,?,?)
            """, (cid, title, bid, now, now))
            db.execute("""
                INSERT INTO conversation_branch(branch_id,conversation_id,name,runtime_chat_id,
                                                runtime_thread_id,runtime_run_id,created_at,updated_at)
                VALUES(?,?,'Main',?,?,?,?,?)
            """, (bid, cid, chat, f"conversation:{cid}:branch:{bid}", f"run:{bid}", now, now))
            db.execute("""
                INSERT INTO conversation_session_state(runtime_chat_id,branch_id,updated_at) VALUES(?,?,?)
            """, (chat, bid, now))
        return chat

    def get_session(self, chat):
        with self._read() as db:
            state, = db.execute("SELECT state_json FROM conversation_session_state WHERE runtime_chat_id=?",
                                (chat,)).fetchone()
            return json.loads(state)

    def get_model_route(self, chat):
        return self.get_session(chat).get("model_route", {})

    def get_context_projection(self, chat):
        return self.get_session(chat).get("context_projection", {})

    def set_model_route(self, chat, route):
        state = self.get_session(chat)
        now = time.time()
        state["model_route"] = dict(route, reasoning_effort="", updated_at=now)
        with self._write() as db:
            return db.execute("""
                UPDATE conversation_session_state SET state_json=?,updated_at=?,version=version+1
                WHERE runtime_chat_id=?
            """, (json.dumps(state), now, chat)).rowcount == 1

    @staticmethod
    def _head(db, chat):
        return db.execute("""
            SELECT conversation_id,branch_id,head_node_id FROM conversation_branch WHERE runtime_chat_id=?
        """, (chat,)).fetchone()

    def append_messages(self, chat, messages):
        assert [m["role"] for m in messages] in (["user"], ["user", "assistant"])
        turn, now, nodes = _id("turn"), time.time(), {}
        with self._write() as db:
            cid, bid, head = self._head(db, chat)
            for message in messages:
                role, text, node = message["role"], message["text"], _id("node")
                nodes[role] = node
                db.execute("""
                    INSERT INTO conversation_node(node_id,conversation_id,role,content_json,content_text,preview,
                                                  turn_id,created_at) VALUES(?,?,?,?,?,?,?,?)
                """, (node, cid, role, json.dumps(text, ensure_ascii=False), text, text[:160], turn, now))
                db.execute("INSERT INTO conversation_node_fts VALUES(?,?,?,?,?)", (node, cid, role, text, text[:160]))
                db.execute("""
                    INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,kind,created_at)
                    VALUES(?,?,?,?,'continuation',?)
                """, (_id("edge"), cid, head or None, node, now))
                head = node
            db.execute("""
                INSERT INTO conversation_turn(turn_id,conversation_id,branch_id,user_node_id,assistant_node_id,
                                              status,created_at,updated_at) VALUES(?,?,?,?,?,'completed',?,?)
            """, (turn, cid, bid, nodes["user"], nodes.get("assistant", ""), now, now))
            db.execute("""
                UPDATE conversation_branch SET head_node_id=?,version=version+1,updated_at=? WHERE branch_id=?
            """, (head, now, bid))
            db.execute("UPDATE conversation SET updated_at=? WHERE conversation_id=?", (now, cid))

    def canonical_context(self, chat):
        with self._read() as db:
            cid, bid, head = self._head(db, chat)
            rows = db.execute("""
                SELECT node_id,role,content_json FROM conversation_node WHERE conversation_id=? ORDER BY rowid
            """, (cid,)).fetchall()
        assert (rows[-1][0] if rows else "") == head
        # Hash the stored JSON string, including its original quoting, as the Rust cursor does.
        prefix = json.dumps(rows, ensure_ascii=False, separators=(",", ":")).encode()
        cursor = {"conversation_id": cid, "branch_id": bid, "head_node_id": head,
                  "node_count": len(rows), "prefix_sha256": sha256(prefix).hexdigest()}
        return {"cursor": cursor, "messages": [{"role": role, "content": json.loads(raw)} for _, role, raw in rows]}
