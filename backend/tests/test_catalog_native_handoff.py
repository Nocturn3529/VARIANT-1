from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
from types import SimpleNamespace

import pytest

from kernel_runtime.contracts import ExecutionAdmission
from kernel_runtime.lease import KernelLease
from session_catalog.catalog import CatalogError, MountConflict
from session_catalog.mutation_authority import MutationAuthorityController
from session_catalog.mutation_contracts import MutationError
from session_catalog.service import CatalogService
from test_session_catalog import catalog_stack  # noqa: F401


CHAT = "handoff-Δ"
NONCE = "a9" * 16
DDL = """CREATE TABLE IF NOT EXISTS catalog_peer(
    chat_id TEXT PRIMARY KEY, stamp TEXT NOT NULL,
    cleared INTEGER NOT NULL DEFAULT 0, clear_nonce TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID"""


def native_path(service):
    return Path(service.repository.path).with_name("kernel-mounts.sqlite3")


def stamp(record, active=()):
    identity = record.identity
    body = [
        "variant1.catalog-peer.v1", record.chat_id, identity.catalog_release_id,
        identity.selected_category_id, identity.mount_revision or 0, identity.overlay_revision,
        record.mutation_write_enabled, record.mutation_authority_revision,
    ]
    if active:
        body.append(sorted(active))
    return hashlib.sha256(json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()


def clear(service, record, nonce=NONCE):
    with closing(sqlite3.connect(service.repository.path)) as conn:
        active = conn.execute(
            "SELECT slot_id, version, draft_id, activation_id FROM astb_activation "
            "WHERE chat_id=? AND active=1", (record.chat_id,),
        ).fetchall()
    with closing(sqlite3.connect(native_path(service))) as conn, conn:
        conn.execute(DDL)
        conn.execute("INSERT OR REPLACE INTO catalog_peer VALUES(?,?,1,?)",
                     (record.chat_id, stamp(record, active), nonce))
    return {
        "expected_native_clear_nonce": nonce,
        "expected_release_id": record.identity.catalog_release_id,
        "expected_runtime_version": record.version,
    }


def activate_fixture(service, chat):
    service.runtime_registry.set_mutation_write_enabled(chat, True, actor="fixture")
    draft = service.mutation.propose(
        chat, kind="create", slot="build/7", alias="saved_helper", purpose="Return a fixed value.",
        schema={"type": "object", "properties": {"value": {"type": "string"}}},
        source="def run(arguments):\n    return 'fixture'\n", tests=[],
    )
    with closing(sqlite3.connect(service.repository.path)) as conn, conn:
        conn.execute("UPDATE mutation_draft SET status='active' WHERE draft_id=?", (draft["draft_id"],))
        conn.execute(
            "INSERT INTO astb_slot_version VALUES(?,?,1,?,?,0,'','lkg',0)",
            (chat, draft["slot_id"], draft["draft_id"], draft["source_sha256"]),
        )
        conn.execute(
            "INSERT INTO astb_activation VALUES(?,?,?,1,?,1,'activate',1,'digest',0)",
            (f"fixture-{chat}", chat, draft["slot_id"], draft["draft_id"]),
        )
        conn.execute(
            "INSERT INTO mutation_probation VALUES(?,?,1,?,0,1,'lkg',1,1,0,0,0)",
            (chat, draft["slot_id"], draft["draft_id"]),
        )
        conn.execute("UPDATE astb_chat_runtime SET overlay_revision=1 WHERE chat_id=?", (chat,))
    return draft


def reopen(service):
    return CatalogService(
        database_path=service.repository.path, artifact_store=service.artifact_store,
        registry=service.registry, broker=service.broker, runtime_registry=service.runtime_registry,
        enabled_resolver=service.enabled_resolver, mutation_allowed=lambda: True,
    )


def test_older_profiles_unrelated_chats_and_uncleared_rows_are_unchanged(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    service.select(CHAT, "build")
    before, original = service.namespace_document(CHAT)
    path = native_path(service)
    assert not path.exists()
    with closing(sqlite3.connect(path)) as conn, conn:
        conn.execute("CREATE TABLE unrelated(n INTEGER)")
    assert service.namespace_document(CHAT)[1] == original
    with closing(sqlite3.connect(path)) as conn, conn:
        conn.execute(DDL)
        conn.execute("INSERT INTO catalog_peer VALUES('other','broken',1,'bad')")
        conn.execute("INSERT INTO catalog_peer VALUES(?,?,0,'')", (CHAT, stamp(runtimes.runtime(CHAT))))
    assert not service.native_handoff_status(CHAT)["required"]
    assert service.namespace_document(CHAT) == (before, original)
    with pytest.raises(CatalogError, match="Cannot verify"):
        service.namespace_document("other")
    assert runtimes.repository.get_runtime("other") is None


@pytest.mark.asyncio
async def test_native_clear_fences_authority_retires_old_grants_and_keeps_history(catalog_stack):
    _, _, runtimes, _, _, service, manager = catalog_stack
    service.select(CHAT, "build")
    draft = activate_fixture(service, CHAT)
    old, old_refs = service.namespace_document(CHAT)
    saved = {row["alias"]: row["ref_id"] for row in old["capabilities"]}
    api = old["python_apis"]["session"]["methods"][0]["ref_id"]
    assert {saved["read_file"], saved["saved_helper"], api} <= old_refs.keys()
    service.select(CHAT, "explore")
    retained, retained_refs = service.namespace_document(CHAT)
    assert saved["read_file"] in retained["retained_capability_ref_ids"]
    service.select("other", "build")
    activate_fixture(service, "other")
    unrelated = service.namespace_document("other")
    prior = runtimes.runtime(CHAT)
    confirmation = clear(service, prior)
    original_peer = native_path(service).read_bytes()
    service = reopen(service)
    assert service.native_handoff_status(CHAT) == {
        "chat_id": CHAT, "required": True, "matches": True, "clear_nonce": NONCE,
        "catalog_release_id": prior.identity.catalog_release_id, "runtime_version": prior.version,
    }
    authority = MutationAuthorityController(
        SimpleNamespace(require_runtime=lambda: SimpleNamespace(session_runtimes=runtimes)), service,
    )
    route = dict(provider="fixture", model="fixture", adapter="fixture")
    disabled = authority.mutation_toggle_status(CHAT, **route)
    assert disabled["locked"] and not disabled["enabled"] and not disabled["effective_enabled"]
    ctx = SimpleNamespace(chat_id=CHAT, slot_id=draft["slot_id"], slot_version=1)
    for call in [
        lambda: service.select(CHAT, "build"), lambda: service.reset(CHAT),
        lambda: service.namespace_document(CHAT), lambda: service.runtime_prompt(CHAT, "read a file"),
        lambda: manager.namespace_document(CHAT, prior.identity),
        lambda: service.repository.reset_mount(CHAT),
        lambda: service.repository.retained_categories(CHAT, service.current_release_id),
        lambda: service.mutation.active_overlays(CHAT, service.repository.current(), mount_revision=1),
        lambda: service.mutation.rollback(CHAT, "build/7"),
        lambda: authority.set_mutation(CHAT, enabled=True, expected_revision=1, **route),
    ]:
        with pytest.raises(CatalogError, match="native host cleared"):
            call()
    with pytest.raises(CatalogError):
        await service.mutation.invoke(ctx, {})
    with pytest.raises(CatalogError):
        await service.structural_rebase(CHAT)
    assert runtimes.runtime(CHAT) == prior
    assert service.namespace_document("other") == unrelated

    result = await service.structural_rebase(CHAT, **confirmation)
    assert result["changed"] and result["native_clear_acknowledged"]
    assert result["catalog_release_id"] == prior.identity.catalog_release_id
    service = reopen(service)
    assert not service.native_handoff_status(CHAT)["required"]
    updated = runtimes.runtime(CHAT)
    assert updated.kernel_generation == prior.kernel_generation + 1
    assert updated.identity.mount_revision == prior.identity.mount_revision + 1
    assert updated.mutation_authority_revision == prior.mutation_authority_revision + 1
    assert not updated.mutation_write_enabled and not updated.identity.overlay_revision
    assert updated.identity.selected_category_id == ""
    fresh, refs = service.namespace_document(CHAT)
    assert not fresh["retained_category_ids"] and not fresh["retained_capability_ref_ids"]
    assert api not in refs
    assert not fresh["mutation"]["status"]["active"]
    assert not fresh["mutation"]["status"]["probation"]
    with pytest.raises(MutationError):
        await service.mutation.invoke(ctx, {})
    with pytest.raises(MutationError):
        service.mutation._draft(CHAT, draft["draft_id"])
    service.select(CHAT, "build")
    remounted, refs = service.namespace_document(CHAT)
    assert not ({k for k, v in retained_refs.items() if v.slot_id} & refs.keys())
    assert not ({k for k, v in old_refs.items() if v.slot_id} & refs.keys())
    assert all(k == v.opaque_id == v.to_dict()["ref_id"] for k, v in refs.items())
    assert "saved_helper" not in {row["alias"] for row in remounted["capabilities"]}
    assert all(row["ref_id"] in refs for row in remounted["capabilities"])
    for group in ("mounted_objects", "python_apis"):
        for obj in remounted[group].values():
            assert all(method["ref_id"] in refs for method in obj["methods"])
    fresh_id = next(row["ref_id"] for row in remounted["capabilities"] if row["alias"] == "read_file")
    service.select(CHAT, "explore")
    fresh, refs = service.namespace_document(CHAT)
    assert fresh_id in fresh["retained_capability_ref_ids"] and fresh_id in refs
    assert not set(saved.values()).intersection(refs)
    assert NONCE not in json.dumps(fresh)
    assert service.namespace_document("other") == unrelated
    assert native_path(service).read_bytes() == original_peer
    with closing(sqlite3.connect(service.repository.path)) as db:
        for table in ("mutation_draft", "astb_slot_version", "astb_activation",
                      "mutation_probation", "mutation_receipt"):
            assert db.execute(f"SELECT COUNT(*) FROM {table} WHERE chat_id=?", (CHAT,)).fetchone()[0] == 1


@pytest.mark.asyncio
async def test_retained_activation_is_part_of_confirmation_even_with_zero_overlay(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    service.select(CHAT, "build")
    activate_fixture(service, CHAT)
    runtimes.set_mutation_write_enabled(CHAT, False, actor="fixture")
    service.reset(CHAT)
    prior = runtimes.runtime(CHAT)
    assert prior.identity.overlay_revision == 0 and not prior.mutation_write_enabled
    assert service.mutation.status(CHAT)["active"]
    evidence = clear(service, prior)
    assert service.native_handoff_status(CHAT)["matches"]
    with closing(sqlite3.connect(service.repository.path)) as db, db:
        db.execute("UPDATE astb_activation SET activation_id='replacement' WHERE chat_id=?", (CHAT,))
    assert not service.native_handoff_status(CHAT)["matches"]
    with pytest.raises(MountConflict):
        await service.structural_rebase(CHAT, **evidence)
    assert runtimes.runtime(CHAT) == prior
    await service.structural_rebase(CHAT, **clear(service, prior, "b7" * 16))
    assert not service.mutation.status(CHAT)["active"]


@pytest.mark.asyncio
async def test_lease_rejects_pre_clear_seed_object_and_api_after_remount(catalog_stack, tmp_path):
    _, _, runtimes, _, _, service, manager = catalog_stack
    service.select(CHAT, "build")
    original, _ = service.namespace_document(CHAT)
    prior = runtimes.runtime(CHAT)
    await service.structural_rebase(CHAT, **clear(service, prior))
    service.select(CHAT, "build")
    mounted, _ = service.namespace_document(CHAT)
    service.select(CHAT, "explore")
    current = runtimes.runtime(CHAT)
    lease = KernelLease(
        manager=manager, chat_id=CHAT, generation=current.kernel_generation,
        identity=current.identity, generation_root=str(tmp_path), workspace_root=str(tmp_path),
        workspace_fingerprint="fixture", workspace_roots=(), workspace_revision=1,
    )
    document = lease._descriptor_document()
    lease._admissions["cell"] = ExecutionAdmission(
        execution_id="cell", chat_id=CHAT, run_id="run", outer_tool_call_id="outer",
        generation=lease.generation, catalog_release_id=document["catalog_release_id"],
        mount_revision=document["mount_revision"], selected_category_id="explore",
        overlay_revision=0, environment_digest=current.identity.environment_digest,
        workspace_root_ids=(str(tmp_path),), namespace_document=document,
        retained_capability_ref_ids=tuple(document["retained_capability_ref_ids"]),
    )

    async def invoke(descriptor, nested):
        return await lease._invoke_from_kernel({
            **descriptor, "request_id": nested, "execution_id": "cell", "outer_tool_call_id": "outer",
            "args": {"path": "fixture.txt"},
        })

    stale = [
        next(row for row in original["capabilities"] if row["alias"] == "read_file"),
        original["mounted_objects"]["artifacts"]["methods"][0],
        original["python_apis"]["session"]["methods"][0],
    ]
    for index, descriptor in enumerate(stale):
        denied = await invoke(descriptor, f"old-{index}")
        assert denied["error"]["code"] == "capability_ref_unavailable"
    current_ref = next(row for row in mounted["capabilities"] if row["alias"] == "read_file")
    reply = await invoke(current_ref, "fresh")
    assert reply["ok"] and reply["result"]["tool"] == "read_file"
    assert lease.process is None and lease.bridge is None


@pytest.mark.asyncio
async def test_handoff_requires_observed_nonce_exact_version_idle_runtime_and_no_kernel(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    service.select(CHAT, "build")
    prior = runtimes.runtime(CHAT)
    evidence = clear(service, prior)
    for change in [
        {"expected_native_clear_nonce": "0" * 32}, {"expected_release_id": "different"},
        {"expected_runtime_version": prior.version + 1}, {"target_release_id": "unverified"},
    ]:
        with pytest.raises(CatalogError):
            await service.structural_rebase(CHAT, **{**evidence, **change})
    admission = runtimes.try_reserve_run(CHAT)
    try:
        with pytest.raises(RuntimeError, match="session_has_active_run"):
            await service.structural_rebase(CHAT, **evidence)
    finally:
        runtimes.finish_run(admission, status="cancelled")
    lease = SimpleNamespace(state="idle")
    runtimes.install_kernel_lease(CHAT, lease)
    try:
        with pytest.raises(CatalogError, match="close the existing kernel"):
            await service.structural_rebase(CHAT, **evidence)
    finally:
        runtimes.remove_kernel_lease(CHAT, lease)
    assert runtimes.runtime(CHAT) == prior
    await service.structural_rebase(CHAT, **evidence)
    with pytest.raises(MountConflict):
        await service.structural_rebase(CHAT, **evidence)
    second = clear(service, runtimes.runtime(CHAT), nonce="03" * 16)
    with pytest.raises(CatalogError):
        service.namespace_document(CHAT)
    with pytest.raises(MountConflict):
        await service.structural_rebase(CHAT, **{**second, "expected_native_clear_nonce": NONCE})
    await service.structural_rebase(CHAT, **second)
    assert runtimes.runtime(CHAT).identity.mount_revision == prior.identity.mount_revision + 2


@pytest.mark.asyncio
async def test_native_handoff_rolls_back_evidence_and_blocks_changed_python_authority(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    service.select(CHAT, "build")
    activate_fixture(service, CHAT)
    prior = runtimes.runtime(CHAT)
    expected = clear(service, prior)
    with closing(sqlite3.connect(service.repository.path)) as conn, conn:
        conn.execute("""CREATE TRIGGER interrupt_clear BEFORE INSERT ON astb_mount_history
            WHEN NEW.reason='native_clear_acknowledged' BEGIN SELECT raise(ABORT,'interrupted'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        await service.structural_rebase(CHAT, **expected)
    assert runtimes.runtime(CHAT) == prior
    with closing(sqlite3.connect(service.repository.path)) as conn, conn:
        assert conn.execute("SELECT active FROM astb_activation WHERE chat_id=?", (CHAT,)).fetchone()[0] == 1
        conn.execute("DROP TRIGGER interrupt_clear")
        conn.execute("UPDATE astb_chat_runtime SET mutation_write_enabled=0 WHERE chat_id=?", (CHAT,))
    assert not service.native_handoff_status(CHAT)["matches"]
    with pytest.raises(MountConflict):
        await service.structural_rebase(CHAT, **expected)
    with pytest.raises(CatalogError):
        service.namespace_document(CHAT)


@pytest.mark.asyncio
@pytest.mark.parametrize("trigger", [
    "BEFORE INSERT ON astb_native_catalog_handoff BEGIN SELECT RAISE(IGNORE); END",
    "BEFORE UPDATE ON astb_activation BEGIN SELECT RAISE(IGNORE); END",
    "BEFORE UPDATE ON mutation_draft BEGIN SELECT RAISE(IGNORE); END",
    "BEFORE INSERT ON astb_mount_history BEGIN SELECT RAISE(IGNORE); END",
    "AFTER INSERT ON astb_native_catalog_handoff BEGIN "
    "UPDATE astb_chat_runtime SET mutation_write_enabled=1 WHERE chat_id=NEW.chat_id; END",
])
async def test_partial_reset_or_ignored_acknowledgment_rolls_back(catalog_stack, trigger):
    _, _, runtimes, _, _, service, _ = catalog_stack
    service.select("other", "build")
    await service.structural_rebase("other", **clear(service, runtimes.runtime("other"), "97" * 16))
    service.select(CHAT, "build")
    activate_fixture(service, CHAT)
    prior = runtimes.runtime(CHAT)
    expected = clear(service, prior)
    with closing(sqlite3.connect(service.repository.path)) as db, db:
        db.execute(f"CREATE TRIGGER skip_clear {trigger}")
    with pytest.raises(CatalogError):
        await service.structural_rebase(CHAT, **expected)
    service = reopen(service)
    assert runtimes.runtime(CHAT) == prior
    assert service.native_handoff_status(CHAT)["matches"]
    assert not service.native_handoff_status("other")["required"]
    with pytest.raises(CatalogError, match="native host cleared"):
        service.namespace_document(CHAT)
    with closing(sqlite3.connect(service.repository.path)) as db, db:
        assert db.execute("SELECT chat_id FROM astb_native_catalog_handoff").fetchall() == [("other",)]
        assert db.execute("SELECT active FROM astb_activation WHERE chat_id=?", (CHAT,)).fetchone() == (1,)
        assert db.execute("SELECT status FROM mutation_draft WHERE chat_id=?", (CHAT,)).fetchone() == ("active",)
        assert db.execute("SELECT chat_id FROM astb_mount_history WHERE reason='native_clear_acknowledged'").fetchall() == [("other",)]
        db.execute("DROP TRIGGER skip_clear")
    await service.structural_rebase(CHAT, **expected)
    assert not service.mutation.status(CHAT)["active"]


def test_uncheckpointed_marker_blocks_without_creating_native_files(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    record = runtimes.ensure_runtime(CHAT)
    path = native_path(service)
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute(DDL)
        db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        db.execute("INSERT INTO catalog_peer VALUES(?,?,1,?)", (CHAT, stamp(record), NONCE))
        db.commit()
        assert Path(str(path) + "-wal").stat().st_size > 0
        with pytest.raises(CatalogError):
            service.namespace_document(CHAT)
        assert service.native_handoff_status(CHAT)["matches"]
    assert not Path(str(path) + "-wal").exists()
    assert service.native_handoff_status(CHAT)["required"]
    assert not Path(str(path) + "-wal").exists()
    assert not Path(str(path) + "-shm").exists()


@pytest.mark.asyncio
async def test_rotated_grants_survive_python_only_restore_and_cleanup_is_scoped(catalog_stack):
    _, _, runtimes, _, _, service, _ = catalog_stack
    grants = {}
    for chat, nonce in [(CHAT, NONCE), ("other", "31" * 16)]:
        service.select(chat, "build")
        prior = runtimes.runtime(chat)
        await service.structural_rebase(chat, **clear(service, prior, nonce))
        service.select(chat, "build")
        grants[chat] = service.namespace_document(chat)[1]
    native_path(service).rename(native_path(service).with_suffix(".offline"))
    reopened = reopen(service)
    for chat in grants:
        assert reopened.namespace_document(chat)[1] == grants[chat]
    reopened.repository.delete_chat_state(CHAT)
    with closing(sqlite3.connect(reopened.repository.path)) as db:
        assert db.execute("SELECT chat_id FROM astb_native_catalog_handoff").fetchall() == [("other",)]
    assert reopened.namespace_document("other")[1] == grants["other"]
