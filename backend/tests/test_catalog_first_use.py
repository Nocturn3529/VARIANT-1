"""Only the reviewed first Python release may initialize an empty native chat."""

from contextlib import closing
import sqlite3

import pytest

from session_catalog import native_handoff
from session_catalog.catalog import CatalogError
from session_runtime import RuntimeIdentity
from test_catalog_native_handoff import CHAT, DDL, native_path, stamp
from test_session_catalog import catalog_stack


def native_chat(stack):
    _, _, runtimes, _, _, catalog, _ = stack
    row = runtimes.repository.ensure_runtime(CHAT, RuntimeIdentity(mount_revision=0))
    with closing(sqlite3.connect(native_path(catalog))) as db, db:
        db.execute(DDL)
        db.execute("INSERT INTO catalog_peer VALUES(?,?,0,'')", (CHAT, stamp(row)))
        db.execute("CREATE TABLE catalog_retired_chat(chat_id TEXT PRIMARY KEY)")
        db.execute("CREATE TABLE mounts(chat_id TEXT PRIMARY KEY, mount_revision,epoch,catalog_release_id,category_id)")
        db.execute("INSERT INTO mounts VALUES(?,7,5,'native-only','build')", (CHAT,))
        db.execute("CREATE TABLE mutation_authority(chat_id TEXT PRIMARY KEY, generation,write_enabled,"
                   "authority_revision,overlay_revision)")
        db.execute("INSERT INTO mutation_authority VALUES(?,4,1,5,2)", (CHAT,))
    return catalog, runtimes, row


def reviewed(catalog):
    status = catalog.native_handoff_status(CHAT)
    assert status["required"] and status["matches"] and status["catalog_release_id"] == ""
    assert len(status["clear_nonce"]) == 32
    return {
        "expected_native_clear_nonce": status["clear_nonce"],
        "expected_runtime_version": status["runtime_version"],
        "expected_release_id": "",
    }


@pytest.mark.asyncio
async def test_only_consent_initializes_the_matching_catalog_once(catalog_stack):
    catalog, runtimes, row = native_chat(catalog_stack)
    original = native_path(catalog).read_bytes()
    assert catalog.needs_native_handoff(CHAT)
    with pytest.raises(CatalogError, match="Review"):
        catalog.select(CHAT, "build")
    with pytest.raises(CatalogError, match="Review"):
        catalog.namespace_document(CHAT)
    assert runtimes.repository.get_runtime(CHAT) == row
    proof = reviewed(catalog)
    wrong = {**proof, "expected_runtime_version": row.version + 1}
    with pytest.raises(CatalogError):
        await catalog.structural_rebase(CHAT, **wrong)
    assert reviewed(catalog) == proof
    outcome = await catalog.structural_rebase(CHAT, **proof)
    assert outcome["changed"] and outcome["catalog_release_id"] == catalog.current_release_id
    result = runtimes.repository.get_runtime(CHAT)
    assert not result.mutation_write_enabled and result.mutation_authority_revision == 1
    assert result.kernel_generation == 1 and result.identity.mount_revision == 1
    assert not result.identity.selected_category_id and result.identity.overlay_revision == 0
    assert not catalog.needs_native_handoff(CHAT)
    assert native_handoff.grant_epoch(catalog.repository.path, CHAT) == proof["expected_native_clear_nonce"]
    with pytest.raises(CatalogError):
        await catalog.structural_rebase(CHAT, **proof)
    assert runtimes.repository.get_runtime(CHAT) == result
    assert native_path(catalog).read_bytes() == original


@pytest.mark.asyncio
@pytest.mark.parametrize("change", [
    "UPDATE mounts SET epoch=epoch+1",
    "UPDATE mounts SET category_id='operate'",
    "UPDATE mutation_authority SET authority_revision=authority_revision+1",
    "UPDATE catalog_peer SET stamp=lower(hex(randomblob(32)))",
    "DELETE FROM mounts",
    "INSERT INTO catalog_retired_chat SELECT chat_id FROM mounts",
])
async def test_modified_native_mount_invalidates_review(catalog_stack, change):
    catalog, runtimes, row = native_chat(catalog_stack)
    proof = reviewed(catalog)
    with closing(sqlite3.connect(native_path(catalog))) as db, db:
        db.execute(change)
    with pytest.raises(CatalogError):
        await catalog.structural_rebase(CHAT, **proof)
    assert runtimes.repository.get_runtime(CHAT) == row
    assert catalog.needs_native_handoff(CHAT)


@pytest.mark.asyncio
@pytest.mark.parametrize("change", [
    "UPDATE astb_chat_runtime SET mount_revision=1",
    "UPDATE astb_chat_runtime SET mutation_write_enabled=1",
    "UPDATE astb_chat_runtime SET creation_saga_state='worker:scheduled'",
    "UPDATE astb_chat_runtime SET trust_profile='other'",
    "UPDATE astb_chat_runtime SET kernel_generation=3",
    "INSERT INTO astb_mount_history VALUES(?,1,'old','build','prior',1)",
    "CREATE TRIGGER interrupted AFTER INSERT ON astb_mount_history BEGIN SELECT RAISE(ABORT,'interrupted'); END",
])
async def test_python_history_or_failed_persistence_keeps_release_unassigned(catalog_stack, change):
    catalog, runtimes, _ = native_chat(catalog_stack)
    proof = reviewed(catalog)
    with closing(sqlite3.connect(catalog.repository.path)) as db, db:
        db.execute(change, (CHAT,) if "?" in change else ())
    before = runtimes.repository.get_runtime(CHAT)
    with pytest.raises((CatalogError, sqlite3.IntegrityError)):
        await catalog.structural_rebase(CHAT, **proof)
    assert runtimes.repository.get_runtime(CHAT) == before
    assert catalog.needs_native_handoff(CHAT)
    with closing(sqlite3.connect(catalog.repository.path)) as db:
        assert not db.execute("SELECT 1 FROM astb_mount_history WHERE reason='native_clear_acknowledged'").fetchall()
