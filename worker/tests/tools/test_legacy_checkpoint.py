"""Exercise legacy notebook recovery using offline rows and a disposable native worker."""

from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import sqlite3
from tempfile import TemporaryDirectory

import pytest

from core_invariants import canonical_digest
from tests.artifact_fixture import ContentAddressedArtifactStore
from tests.host.test_host import ROOT, frame, native_session, provider, running, submit
from tests.chat.test_continuity import command, release
from tests.profiles.test_profile_handoff import open_profile, pytestmark


def _stopped_copy(source, target):
    target.parent.mkdir(parents=True, exist_ok=True)
    assert not target.exists()
    with closing(sqlite3.connect(source.resolve(strict=True).as_uri() + "?mode=ro", uri=True)) as db:
        with closing(sqlite3.connect(target)) as copy:
            db.backup(copy)


def _handoff(source, target, sid, workspace):
    """Build a new pre-native profile with one completed cell and an older catalog.

    Reuse the current worker's actual value encoding and platform description. The
    destination only contains the historical public records, with no native keys,
    live process state, approvals or profile locks copied from the scratch host.
    """
    assert not (source / "backend.json").exists() and not (target / "backend.json").exists()
    transcript = "data/conversations/conversations.sqlite3"
    _stopped_copy(source / transcript, target / transcript)
    base = target / "data/astb"
    base.mkdir()
    original = source / "data/astb"
    cells = "kernel-cells.sqlite3"
    with closing(sqlite3.connect(original / cells)) as db:
        cell, = db.execute("SELECT * FROM kernel_cell_ledger WHERE chat_id=?", (sid,))
    with closing(sqlite3.connect(base / cells)) as db, db:
        db.executescript((ROOT / "rust/runtime/src/kernel/ledger.sql").read_text(encoding="utf-8"))
        db.execute("INSERT INTO kernel_cell_ledger VALUES(" + ",".join("?" for _ in cell) + ")", cell)
        db.execute("INSERT INTO kernel_generation_watermark VALUES(?,1)", (sid,))

    old = ContentAddressedArtifactStore(original / "artifacts")
    dest = ContentAddressedArtifactStore(base / "artifacts")
    with closing(sqlite3.connect(original / "artifacts/artifact-grants.sqlite3")) as db:
        grants = db.execute("SELECT kind,ref,media_type FROM artifact_grant WHERE scope=?", (sid,)).fetchall()
    docs = {}
    for kind, ref, media in grants:
        raw = old.read_bytes_scoped(ref, sid)
        if kind in ("kernel_capsule_value", "kernel_cell_source", "kernel_cell_result", "kernel_output_evidence"):
            assert dest.put_bytes(raw, scope=sid, kind=kind, media_type=media).ref == ref
        if kind in ("kernel_capsule_manifest", "kernel_checkpoint_attempt", "kernel_checkpoint_outcome"):
            assert kind not in docs
            docs[kind] = json.loads(raw)
    manifest = docs["kernel_capsule_manifest"]
    assert manifest["kernel_generation"] == 1 and manifest["runtime_chat_id"] == sid
    assert len(manifest["values"]) == 1
    if os.name == "nt":
        # The historical Python writer hashed abspath. The native seed uses
        # a verbatim Windows path for this same synthetic project.
        manifest["workspace_digest"] = canonical_digest({
            "schema": "variant1.kernel-workspace-context.v1",
            "roots": [os.path.abspath(workspace)],
        })
    # Historical catalog v5 predates the active host's v6 slot layout.
    document = '{"schema":"variant1.astb.catalog.v1","schema_revision":"5","categories":[]}'
    digest = sha256(document.encode()).hexdigest()
    previous = f"astb.catalog.{digest[:24]}.v0"
    manifest["catalog_release_id"] = previous
    manifest["catalog_digest"] = sha256(b"variant1.catalog-release\0" + previous.encode()).hexdigest()
    capsule = dest.put_json(manifest, kind="kernel_capsule_manifest", scope=sid)
    dest.put_json({
        "schema": "variant1.kernel-capsule-pointer.v1", "capsule_id": manifest["capsule_id"],
        "runtime_chat_id": sid, "origin_runtime_chat_id": sid, "kernel_generation": 1,
        "capsule_ref": capsule.ref, "reason": "capture", "recorded_at": manifest["created_at"],
    }, kind="kernel_capsule_pointer", scope=sid)
    intent = docs["kernel_checkpoint_attempt"]
    intent["capsule_ref"] = capsule.ref
    attempt = dest.put_json(intent, kind="kernel_checkpoint_attempt", scope=sid)
    outcome = docs["kernel_checkpoint_outcome"]
    outcome.update(attempt_ref=attempt.ref, capsule_ref=capsule.ref)
    dest.put_json(outcome, kind="kernel_checkpoint_outcome", scope=sid)
    with closing(sqlite3.connect(base / "astb.sqlite3")) as db, db:
        db.executescript((ROOT / "rust/host/src/sessions/interactive/schema.sql").read_text(encoding="utf-8"))
        db.execute("""
            CREATE TABLE session_catalog_release(release_id TEXT PRIMARY KEY,content_sha256 TEXT,
                                                 document_json TEXT,artifact_ref TEXT,status TEXT)
        """)
        db.execute("INSERT INTO session_catalog_release VALUES(?,?,?,?,'active')",
                   (previous, digest, document, f"artifact://sha256/{digest}"))
        db.execute("""
            INSERT INTO astb_chat_runtime(chat_id,lifecycle_state,action_surface,provider_tool_schema_revision,
                graph_revision,catalog_release_id,environment_digest,trust_profile,kernel_generation,
                disclosure_profile_id,disclosure_profile_revision,selected_category_id,mount_revision,created_at,updated_at)
            VALUES(?,'active','trusted-local.v1','ipython.portable.v6','chat.ipython.v2',?,?,'trusted-local.v1',
                   1,'disclosure.topk.v1','1','build',1,?,?)
        """, (sid, previous, manifest["environment_digest"], manifest["created_at"], manifest["created_at"]))


def seed_profile(profile, marker, *, close=True):
    assert not (profile / "backend.json").exists()
    assert not (profile / "data/astb").exists()
    assert not (profile / "data/conversations/conversations.sqlite3").exists()
    assert marker.resolve().is_relative_to(profile.resolve()) and not marker.exists()
    config = profile / "config/llm_config.json"
    document = json.loads(config.read_bytes())
    document["action_surface"]["kernel"]["checkpoint"].update(enabled=True, restore_on_boot=True)
    config.write_text(json.dumps(document))
    workspace = profile / "synthetic-workspace"
    workspace.mkdir()
    with TemporaryDirectory(prefix="checkpoint-") as root:
        source = Path(root).resolve()
        (source / "config").mkdir()
        shutil.copyfile(config, source / "config/llm_config.json")
        with running(source, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "chat:project:set", "chat_id": sid,
                                "root": str(workspace), "request_id": "workspace"}))
            frame(ws, "chat:project:result", chat_id=sid, request_id="workspace", ok=True)
            submit(ws, sid, "seed", "Save a variable.")
            run = frame(ws, "start", ticket_id="seed")["run_id"]
            done = frame(ws, "done", run_id=run, durable=True)
            frame(ws, "run:settled", run_id=run)
            assert done["status"] == "ok", done["text"]
            assert marker.read_text() == "x"
            if close:
                release(ws, sid, 1)
            host.shutdown()
        _handoff(source, profile, sid, workspace)
    return sid


def seed(profile, provider, monkeypatch, *, close=True):
    marker = profile / "observed"
    provider.tool = {"category": "build", "code":
        f"with open({str(marker)!r},'a') as f: f.write('x')\n"
        "del f\nnumber = {'saved': 41}\nprint(number['saved'])"}
    return seed_profile(profile, marker, close=close), marker


@pytest.mark.parametrize("close", [True, False], ids=["release", "shutdown"])
def test_native_sees_saved_legacy_checkpoint_after_clean_close(tmp_path, provider, monkeypatch, close):
    sid, marker = seed(tmp_path, provider, monkeypatch, close=close)
    calls = len(provider.calls)
    with open_profile(tmp_path, "native", monkeypatch) as (ws, session):
        assert session["id"] == sid
        saved = command(ws, sid, "continuity.get")
        outcome = saved["latest_checkpoint"]
        assert outcome["status"] == "captured", outcome
        assert outcome["boundary"] == ("operator_release" if close else "backend_shutdown")
        assert outcome["runtime_chat_id"] == sid and outcome["kernel_generation"] == 1
        assert outcome["capsule_ref"] == saved["latest_capsule"]["capsule_ref"]
        assert saved["latest_recoverable_checkpoint"]["evidence_ref"] == outcome["evidence_ref"]
        assert marker.read_text() == "x" and len(provider.calls) == calls
