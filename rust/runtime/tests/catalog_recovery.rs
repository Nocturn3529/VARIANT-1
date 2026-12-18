use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;
use variant1_runtime::{
    broker::{ToolRegistry, ToolRuntime},
    catalog::Catalog,
    kernel::{KernelConfig, KernelManager},
    mutation::storage::{Lease, Storage},
    mutation_worker::MutationWorkerClient,
};

const CHAT: &str = "repair";
const NEIGHBOR: &str = "repair:other";

struct Fixture {
    tools: ToolRuntime,
    kernel: KernelManager,
    storage: Storage,
    db: Connection,
    root: TempDir,
}

impl Fixture {
    fn open(root: TempDir) -> Result<Self> {
        let path = root.path();
        let inert = path.join("inert-worker");
        fs::write(&inert, [])?;
        let mut config = KernelConfig::packaged(&inert, path, "catalog-repair")?;
        config.stop_new_kernels = true;
        let kernel = KernelManager::open(config)?;
        let mut registry = ToolRegistry::default();
        registry.mutation_worker(MutationWorkerClient::packaged(
            &inert,
            &path.join("workers"),
        )?);
        let tools = ToolRuntime::with_registry(path, "catalog-repair", &kernel, registry)?;
        let storage = Storage::open(path.join("data/astb"))?;
        let db = Connection::open(path.join("data/astb/kernel-mounts.sqlite3"))?;
        Ok(Self {
            tools,
            kernel,
            storage,
            db,
            root,
        })
    }

    async fn close(self) -> Result<TempDir> {
        self.kernel.shutdown().await?;
        self.tools.shutdown()?;
        Ok(self.root)
    }

    fn seed(&self, chat: &str, expected: u64) -> Result<Lease> {
        self.tools.select(chat, "build")?;
        let generation = self.kernel.generation(chat)?;
        self.storage.observe_generation(chat, generation)?;
        self.tools
            .set_mutation(chat, true, expected, &json!({"kind":"test"}))?;
        let lease = self.storage.lease(chat, generation, true)?;
        let draft=self.storage.propose(&lease,&json!({
            "slot_id":format!("{}/build/7",lease.catalog_release_id),
            "category_id":"build","position":7,"declared_kind":"create","alias":"fixture_echo",
            "purpose":"Disposable projection","params":{"text":{"type":"string","required":true}},
            "parameter_order":["text"],"schema":{"type":"object"},
            "source_ref":"artifact://sha256/test","source_sha256":"a".repeat(64)
        }))?;
        let id = draft["draft_id"].as_str().unwrap();
        self.storage.validated(&lease, id, &json!({"ok":true}))?;
        self.storage.tested(
            &lease,
            id,
            &json!({"ok":true,"authority":"host"}),
            &json!([]),
        )?;
        self.storage.activate(&lease, id, |_| Ok(()))?;
        let state = self.tools.catalog_status(chat)?;
        assert_eq!(state["rebase_required"], false);
        assert_eq!(state["active_slots"].as_array().unwrap().len(), 1);
        self.storage.lease(chat, generation, true)
    }

    fn unbound_rebase(&self, lease: &Lease) -> Result<Value> {
        self.tools.catalog_rebase(
            &lease.chat_id,
            lease.generation,
            &lease.catalog_release_id,
            lease.mount_revision,
            &lease.catalog_release_id,
        )
    }

    fn rebase(&self, lease: &Lease) -> Result<Value> {
        self.tools.catalog_rebase_checked(
            &lease.chat_id,
            lease.generation,
            &lease.catalog_release_id,
            lease.mount_revision,
            &lease.catalog_release_id,
            "stale_mutation_overlay",
        )
    }

    fn evidence(&self) -> Result<Vec<String>> {
        let mut values = Vec::new();
        for (table, cols) in [
            (
                "mutation_activation",
                "quote(draft_id)||quote(version)||quote(active)||quote(receipt_digest)",
            ),
            (
                "mutation_version",
                "quote(content_sha256)||quote(method_heads_json)||quote(status)",
            ),
            (
                "mutation_draft",
                "quote(body_json)||quote(validation_json)||quote(host_test_json)",
            ),
            (
                "mutation_receipt",
                "quote(receipt_id)||quote(payload_json)||quote(receipt_digest)",
            ),
        ] {
            values.extend(
                self.db
                    .prepare(&format!(
                        "SELECT {cols} FROM {table} WHERE chat_id=? ORDER BY rowid"
                    ))?
                    .query_map([CHAT], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(values)
    }

    fn assert_blocked(&self, lease: &Lease) -> Result<()> {
        let version = || {
            self.db
                .query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))
        };
        let before = version()?;
        let status = self.tools.catalog_status(CHAT)?;
        assert_eq!(status["rebase_required"], true);
        assert_eq!(status["rebase_hint"]["reason"], "stale_mutation_overlay");
        assert_eq!(
            status["rebase_hint"]["expected_mount_revision"],
            lease.mount_revision
        );
        assert_eq!(
            status["rebase_hint"]["expected_release_id"],
            lease.catalog_release_id
        );
        assert_eq!(
            status["rebase_hint"]["target_release_id"],
            lease.catalog_release_id
        );
        assert_eq!(status["kernel_generation"], lease.generation);
        assert_eq!(status["control_generation"], lease.generation);
        assert_eq!(status["idle_reset_supported"], false);
        assert_eq!(status["mutation_authority_revision"], lease.revision);
        assert_eq!(status["mutation_effective_enabled"], false);
        assert_eq!(status["active_slots"], json!([]));
        assert!(!status.to_string().contains("private-fragment"));
        assert!(status["catalog_index"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["enabled"] == false));
        assert_eq!(
            self.tools.catalog_top_k(CHAT, "fixture_echo", 1)?,
            json!([])
        );
        assert!(self.tools.select(CHAT, "explore").is_err());
        assert!(self
            .tools
            .catalog_reset(
                CHAT,
                lease.generation,
                &lease.catalog_release_id,
                lease.mount_revision
            )
            .is_err());
        assert!(self.storage.check(lease, true).is_err());
        assert!(self.storage.lease(CHAT, lease.generation, false).is_err());
        assert!(self
            .tools
            .set_mutation(CHAT, true, lease.revision, &json!({}))
            .is_err());
        assert_eq!(
            self.storage.authority(CHAT)?["effective_write_enabled"],
            false
        );
        assert_eq!(self.tools.catalog_status(CHAT)?, status);
        assert_eq!(version()?, before);
        Ok(())
    }
}

#[tokio::test]
async fn active_record_failures_require_explicit_repair_and_preserve_private_evidence() -> Result<()>
{
    for sql in [
        "DELETE FROM mutation_version WHERE chat_id=?",
        "UPDATE mutation_version SET method_heads_json='private-fragment' WHERE chat_id=?",
        "UPDATE mutation_version SET method_heads_json='{}' WHERE chat_id=?",
        "UPDATE mutation_draft SET body_json='private-fragment' WHERE chat_id=?",
        "UPDATE mutation_draft SET validation_json='private-fragment' WHERE chat_id=?",
        "UPDATE mutation_draft SET host_test_json='{}' WHERE chat_id=?",
        "UPDATE mutation_draft SET body_json=json_set(body_json,'$.alias','private-fragment') WHERE chat_id=?",
        "UPDATE mutation_activation SET active=0 WHERE chat_id=?",
        "UPDATE mutation_activation SET draft_id='wrong-id' WHERE chat_id=?",
    ] {
        let f = Fixture::open(tempfile::tempdir()?)?;
        let lease = f.seed(CHAT, 0)?;
        let other = f.seed(NEIGHBOR, 0)?;
        let neighbor = f.tools.catalog_status(NEIGHBOR)?;
        f.db.execute(sql, [CHAT])?;
        let raw = f.evidence()?;
        f.assert_blocked(&lease)?;
        let mut stale = lease.clone();
        stale.generation += 1;
        assert!(f.rebase(&stale).is_err());
        stale = lease.clone();
        stale.mount_revision -= 1;
        assert!(f.rebase(&stale).is_err());
        stale = lease.clone();
        stale.catalog_release_id = "wrong".into();
        assert!(f.rebase(&stale).is_err());
        let pinned = f.kernel.pin_chat(CHAT)?;
        assert!(f.rebase(&lease).is_err());
        drop(pinned);
        assert!(f.unbound_rebase(&lease).is_err());
        let repair = f.rebase(&lease)?;
        assert_eq!(repair["changed"], true);
        assert_eq!(repair["stale_mutation_overlay"], true);
        assert_eq!(repair["discarded_rows"], 0);
        assert_eq!(repair["mutation_evidence_preserved"], true);
        assert_eq!(repair["mount_revision"], lease.mount_revision + 1);
        assert_eq!(f.evidence()?, raw);
        assert!(f.rebase(&lease).is_err());
        assert!(f.storage.check(&lease, false).is_err());
        assert_eq!(f.tools.catalog_status(NEIGHBOR)?, neighbor);
        f.storage.check(&other, true)?;
        let reopened = Fixture::open(f.close().await?)?;
        let after = reopened.tools.catalog_status(CHAT)?;
        assert_eq!(after["rebase_required"], false);
        assert!(after["selected_category_id"].is_null());
        assert_eq!(after["retained_category_ids"], json!([]));
        assert_eq!(after["active_slots"], json!([]));
        assert_eq!(after["mutation_enabled"], false);
        assert_eq!(after["mutation_authority_revision"], lease.revision + 1);
        assert_eq!(after["overlay_revision"], 0);
        assert_eq!(reopened.storage.status(CHAT, 100)?["drafts"], json!([]));
        assert_eq!(
            reopened.storage.history(CHAT, 100)?["activations"][0]["active"],
            0
        );
        assert_eq!(reopened.evidence()?, raw);
        let current = reopened.storage.lease(CHAT, lease.generation, false)?;
        assert_eq!(current.epoch, lease.mount_revision + 1);
        assert!(reopened
            .storage
            .lease(CHAT, lease.generation, true)
            .is_err());
        reopened.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_duplicate_seed_alias_is_blocked_before_selection_or_enabling_writes() -> Result<()> {
    let f = Fixture::open(tempfile::tempdir()?)?;
    let lease = f.seed(CHAT, 0)?;
    f.tools
        .set_mutation(CHAT, false, lease.revision, &json!({}))?;
    f.db.execute(
        "UPDATE mutation_draft SET body_json=json_set(body_json,'$.alias','read_file') WHERE chat_id=?",
        [CHAT],
    )?;
    let status = f.tools.catalog_status(CHAT)?;
    assert_eq!(status["rebase_hint"]["reason"], "stale_mutation_overlay");
    assert_eq!(status["mount_revision"], lease.mount_revision);
    assert!(f.tools.select(CHAT, "operate").is_err());
    assert!(f.tools.catalog_prompt(CHAT, "read_file", true).is_err());
    assert!(f
        .tools
        .set_mutation(CHAT, true, lease.revision + 1, &json!({}))
        .is_err());
    assert_eq!(f.tools.catalog_status(CHAT)?, status);
    let fixed = f.rebase(&lease)?;
    assert_eq!(fixed["changed"], true);
    assert_eq!(fixed["mutation"]["authority"]["write_enabled"], false);
    assert_eq!(f.tools.catalog_status(CHAT)?["active_slots"], json!([]));
    f.close().await?;
    Ok(())
}

#[tokio::test]
async fn ignored_writes_and_conflicting_epochs_roll_back_the_whole_repair() -> Result<()> {
    let f = Fixture::open(tempfile::tempdir()?)?;
    let lease = f.seed(CHAT, 0)?;
    f.db.execute(
        "UPDATE mutation_version SET method_heads_json='null' WHERE chat_id=?",
        [CHAT],
    )?;
    let raw = f.evidence()?;
    for operation in ["INSERT ON mounts", "UPDATE ON mutation_authority"] {
        f.db.execute_batch(&format!(
            "CREATE TRIGGER deny_repair BEFORE {operation} BEGIN SELECT RAISE(IGNORE); END;"
        ))?;
        assert!(f.rebase(&lease).is_err());
        f.db.execute_batch("DROP TRIGGER deny_repair")?;
        assert_eq!(f.evidence()?, raw);
        f.assert_blocked(&lease)?;
    }
    f.db.execute(
        "UPDATE mutation_probation SET epoch=? WHERE chat_id=?",
        rusqlite::params![lease.mount_revision + 1, CHAT],
    )?;
    assert!(f.rebase(&lease).is_err());
    assert_eq!(f.evidence()?, raw);
    f.assert_blocked(&lease)?;
    f.close().await?;
    Ok(())
}

#[tokio::test]
async fn disabling_is_always_available_but_new_grants_require_a_clean_epoch() -> Result<()> {
    let f = Fixture::open(tempfile::tempdir()?)?;
    let lease = f.seed(CHAT, 0)?;
    let slot = format!("{}/build/7", lease.catalog_release_id);
    assert!(f.rebase(&lease).is_err());
    assert_eq!(f.unbound_rebase(&lease)?["changed"], false);
    f.db.execute(
        "UPDATE mutation_version SET method_heads_json='null' WHERE chat_id=?",
        [CHAT],
    )?;
    f.tools
        .set_mutation(CHAT, false, lease.revision, &json!({}))?;
    let disabled = f.storage.authority(CHAT)?;
    assert_eq!(disabled["write_enabled"], false);
    assert!(f
        .tools
        .set_mutation(CHAT, true, lease.revision + 1, &json!({}))
        .is_err());
    assert_eq!(f.rebase(&lease)?["changed"], true);
    assert!(f
        .tools
        .set_mutation(CHAT, true, lease.revision + 1, &json!({}))
        .is_err());
    let fresh = f.seed(CHAT, lease.revision + 2)?;
    assert!(f
        .storage
        .rollback(&fresh, &slot, Some(1), |_| Ok(()))
        .is_err());
    assert!(f.storage.active_for(&lease, &slot, 1, "").is_err());
    assert!(f.storage.active_for(&fresh, &slot, 1, "").is_err());
    assert_eq!(
        f.storage.active_for(&fresh, &slot, 2, "")?["alias"],
        "fixture_echo"
    );
    f.close().await?;
    Ok(())
}

#[test]
fn standalone_storage_without_a_peer_table_rejects_retired_and_saved_grants() -> Result<()> {
    let root = tempfile::tempdir()?;
    let storage = Storage::open(root.path())?;
    storage.set_authority(CHAT, true, 0, "host")?;
    let catalog = Catalog::open(
        root.path(),
        vec![json!({"category_id":"build","alias":"read_file"})],
    )?;
    let mount = catalog.mount(CHAT, "build", 1)?;
    let old = mount.document["capabilities"][0].clone();
    assert_eq!(mount.resolve(&old)?, "read_file");
    let db = Connection::open(root.path().join("kernel-mounts.sqlite3"))?;
    db.execute(
        "UPDATE mutation_authority SET overlay_revision=1 WHERE chat_id=?",
        [CHAT],
    )?;
    assert!(mount.resolve(&old).is_err());
    let status = catalog.peek(CHAT)?;
    assert_eq!(status["rebase_required"], true);
    let revision = status["mount_revision"].as_u64().unwrap();
    catalog.structural_rebase(CHAT, catalog.release_id(), revision)?;
    assert!(mount.resolve(&old).is_err());
    assert!(catalog.mount(CHAT, "build", 1)?.resolve(&old).is_err());
    catalog.retire_chat(CHAT)?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM catalog_peer WHERE chat_id=?",
            [CHAT],
            |row| row.get::<_, u64>(0)
        )?,
        0
    );
    assert!(storage.set_authority(CHAT, true, 2, "stale").is_err());
    Ok(())
}
