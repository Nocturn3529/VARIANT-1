use anyhow::{bail, ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use variant1_runtime::{
    catalog::Catalog,
    mutation::storage::{Lease, Storage},
};

const CHAT: &str = "test";
const GENERATION: u64 = 11;

struct Setup {
    root: tempfile::TempDir,
    catalog: Catalog,
    store: Storage,
}
impl Setup {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let catalog = Catalog::open(
            root.path(),
            vec![
                json!({"category_id":"build","alias":"read_file","params":{"path":{"type":"string","required":true}}}),
            ],
        )?;
        catalog.mount(CHAT, "build", GENERATION)?;
        let store = Storage::open(root.path())?;
        store.observe_generation(CHAT, GENERATION)?;
        Ok(Self {
            root,
            catalog,
            store,
        })
    }
    fn enable(&self) -> Result<Lease> {
        self.store.set_authority(CHAT, true, 0, "test")?;
        self.lease()
    }
    fn lease(&self) -> Result<Lease> {
        self.store.lease(CHAT, GENERATION, true)
    }
    fn slot(&self, position: u64) -> String {
        format!("{}/build/{position}", self.catalog.release_id())
    }
    fn propose(&self, lease: &Lease, position: u64, kind: &str, alias: &str) -> Result<String> {
        let data = json!({"slot_id":self.slot(position),"category_id":"build","position":position,
            "declared_kind":kind,"alias":alias,"purpose":"test","params":{"text":{"type":"string"}},
            "parameter_order":["text"],"schema":{"type":"object"},"source_ref":"artifact://sha256/demo","source_sha256":"1".repeat(64),
            "source":"never store raw source","tests":[{"arguments":{"text":"demo"}}]});
        let result = self.store.propose(lease, &data)?;
        Ok(result["draft_id"].as_str().unwrap().to_owned())
    }
    fn candidate(&self, lease: &Lease, position: u64, kind: &str, alias: &str) -> Result<String> {
        let id = self.propose(lease, position, kind, alias)?;
        self.store.validated(lease, &id, &json!({"ok":true}))?;
        self.store.tested(
            lease,
            &id,
            &json!({"ok":true,"authority":"host"}),
            &json!([{"proxy":"write_file","effect_class":"write"}]),
        )?;
        Ok(id)
    }
    fn install(&self, lease: &Lease, position: u64, kind: &str, alias: &str) -> Result<Value> {
        let draft = self.candidate(lease, position, kind, alias)?;
        self.store.activate(lease, &draft, |_| Ok(()))
    }
}

#[test]
fn durable_authority_generation_and_operator_revision_fence_writes() -> Result<()> {
    let app = Setup::new()?;
    let service = &app.store;
    assert_eq!(service.authority(CHAT)?["effective_write_enabled"], false);
    assert!(app.lease().is_err());
    let initial = app.enable()?;
    assert_eq!(initial.revision, 1);
    assert!(service.set_authority(CHAT, true, 0, "stale").is_err());
    assert_eq!(
        service.set_authority(CHAT, true, 1, "same")?["authority_revision"],
        1
    );
    let draft = app.propose(&initial, 7, "create", "echo")?;
    let reopened = Storage::open(app.root.path())?;
    reopened.set_authority(CHAT, false, 1, "test")?;
    reopened.set_authority(CHAT, true, 2, "test")?;
    assert!(service
        .validated(&initial, &draft, &json!({"ok":true}))
        .is_err());
    assert_eq!(service.draft(CHAT, &draft)?["status"], "draft");
    assert!(service.draft("other", &draft).is_err());
    let lease = app.lease()?;
    assert!(service
        .validated(&lease, &draft, &json!({"ok":true}))
        .is_err());
    reopened.set_allowed(false)?;
    assert!(service.check(&lease, true).is_err());
    assert!(service.lease(CHAT, GENERATION, false).is_ok());
    reopened.set_allowed(true)?;
    assert!(service.check(&lease, true).is_err());
    let lease = app.lease()?;
    reopened.observe_generation(CHAT, GENERATION + 1)?;
    assert!(service.observe_generation(CHAT, GENERATION).is_err());
    assert!(service.check(&lease, false).is_err());
    assert!(app.lease().is_err());
    assert_eq!(service.lease(CHAT, GENERATION + 1, true)?.revision, 3);
    assert!(!app.root.path().join("astb.sqlite3").exists());
    Ok(())
}

#[test]
fn draft_state_and_activation_receipts_rollback_together_with_shared_mount() -> Result<()> {
    let app = Setup::new()?;
    let lease = app.enable()?;
    let service = &app.store;
    let rejected = app.propose(&lease, 7, "create", "broken")?;
    service.validated(
        &lease,
        &rejected,
        &json!({"ok":false,"error":{"code":"syntax"}}),
    )?;
    assert!(service
        .validated(&lease, &rejected, &json!({"ok":true}))
        .is_err());
    assert!(service.activate(&lease, &rejected, |_| Ok(())).is_err());
    let id = app.propose(&lease, 7, "create", "echo")?;
    assert!(service
        .tested(&lease, &id, &json!({"ok":true}), &json!([]))
        .is_err());
    service.validated(&lease, &id, &json!({"ok":true}))?;
    assert!(service.activate(&lease, &id, |_| Ok(())).is_err());
    service.tested(
        &lease,
        &id,
        &json!({"ok":false,"authority":"host","cases_sha256":"case"}),
        &json!([{"proxy":"read_file","effect_class":"read"}]),
    )?;
    let before = service.history(CHAT, 20)?;
    assert!(service
        .activate(&lease, &id, |items| {
            assert_eq!(items[0]["alias"], "echo");
            bail!("projection rejected")
        })
        .is_err());
    assert_eq!(app.lease()?.mount_revision, lease.mount_revision);
    assert_eq!(service.history(CHAT, 20)?, before);
    let result = service.activate(&lease, &id, |items| {
        ensure!(items.len() == 1);
        ensure!(items[0]["slot_version"] == 1);
        ensure!(items[0]["dependencies"][0]["proxy"] == "read_file");
        Ok(())
    })?;
    assert_eq!(result["mount_revision"], lease.mount_revision + 1);
    assert_eq!(
        result["receipt"]["receipt_digest"].as_str().unwrap().len(),
        64
    );
    assert!(service.overlays(CHAT, Some(lease.mount_revision)).is_err());
    let mounted = app.catalog.mount(CHAT, "build", GENERATION)?;
    assert_eq!(mounted.document["mount_revision"], result["mount_revision"]);
    let status = service.status(CHAT, 20)?;
    assert_eq!(status["failures"].as_array().unwrap().len(), 2);
    assert_eq!(status["active"][0]["draft_id"], id);
    assert!(service
        .tested(&app.lease()?, &id, &json!({"ok":true}), &json!([]))
        .is_err());
    assert!(service.draft(CHAT, &id)?.get("source").is_none());
    Ok(())
}

#[test]
fn two_writers_with_the_same_revision_cannot_replace_a_new_parent() -> Result<()> {
    let app = Setup::new()?;
    let enabled = app.enable()?;
    app.install(&enabled, 7, "create", "echo")?;
    let lease = app.lease()?;
    let first = app.candidate(&lease, 7, "revise", "echo")?;
    let second = app.candidate(&lease, 7, "revise", "echo")?;
    let start = Arc::new(Barrier::new(2));
    let workers = [first.clone(), second.clone()].map(|id| {
        let storage = Storage::open(app.root.path()).unwrap();
        let lease = lease.clone();
        let start = start.clone();
        std::thread::spawn(move || {
            start.wait();
            storage.activate(&lease, &id, |_| Ok(()))
        })
    });
    let [one, two] = workers.map(|worker| worker.join().unwrap());
    assert_ne!(one.is_ok(), two.is_ok());
    let lost = if one.is_ok() { second } else { first };
    let current = app.lease()?;
    assert_eq!(current.mount_revision, lease.mount_revision + 1);
    let stale = app.store.activate(&current, &lost, |_| Ok(())).unwrap_err();
    assert!(stale.to_string().contains("stale_mutation_target"));
    assert!(app.store.active(CHAT, &app.slot(7), 1, "").is_err());
    assert!(app.store.active_for(&lease, &app.slot(7), 2, "").is_err());
    assert!(app.store.active_for(&current, &app.slot(7), 2, "").is_ok());
    Ok(())
}

#[test]
fn method_heads_preserve_distinct_drafts_and_recovery_remains_available_when_frozen() -> Result<()>
{
    let app = Setup::new()?;
    let lease = app.enable()?;
    let service = &app.store;
    let first = app.install(&lease, 2, "method", "fetch")?;
    let second = app.install(&app.lease()?, 2, "method", "save")?;
    assert_eq!(
        service.active(CHAT, &app.slot(2), 2, "fetch")?["draft_id"],
        first["draft_id"]
    );
    assert_eq!(
        service.active(CHAT, &app.slot(2), 2, "save")?["draft_id"],
        second["draft_id"]
    );
    assert!(service.active(CHAT, &app.slot(2), 2, "missing").is_err());
    let third = app.install(&app.lease()?, 2, "method", "fetch")?;
    let item = service.overlays(CHAT, None)?.remove(0);
    assert_eq!(item["method_heads"]["base"], true);
    assert_eq!(item["method_heads"]["methods"]["fetch"]["effect"], "write");
    assert_eq!(item["methods"]["fetch"]["draft_id"], third["draft_id"]);
    assert_eq!(item["methods"]["save"]["draft_id"], second["draft_id"]);
    service.set_authority(CHAT, false, 1, "test")?;
    service.set_allowed(false)?;
    let recovery = service.lease(CHAT, GENERATION, false)?;
    let rollback = service.rollback(&recovery, &app.slot(2), None, |_| Ok(()))?;
    assert_eq!(rollback["slot_version"], 2);
    assert!(service.reset(&recovery, None, |_| Ok(())).is_err());
    let reset = service.reset(&service.lease(CHAT, GENERATION, false)?, None, |items| {
        ensure!(items.is_empty());
        Ok(())
    })?;
    assert_eq!(reset["reset_slots"], 1);
    assert!(service.overlays(CHAT, None)?.is_empty());
    assert!(service.active(CHAT, &app.slot(2), 2, "save").is_err());
    Ok(())
}

#[test]
fn probation_records_mechanical_and_semantic_evidence_pauses_and_promotes_once() -> Result<()> {
    let app = Setup::new()?;
    let result = app.install(&app.enable()?, 7, "create", "echo")?;
    let service = &app.store;
    let input = |ok: bool, code: &str| {
        json!({"slot_id":app.slot(7),"draft_id":result["draft_id"],"version":1,"ok":ok,
        "result":{"private":"value"},"error":{"code":code},"duration_ms":1.2,"observed_calls":[{"proxy":"read_file"}]})
    };
    let lease = app.lease()?;
    service.invocation(&lease, &input(false, "worker_timeout"))?;
    service.invocation(&lease, &input(false, "wrong_result"))?;
    service.invocation(&lease, &input(true, ""))?;
    service.set_authority(CHAT, false, 1, "test")?;
    let readonly = service.lease(CHAT, GENERATION, false)?;
    let paused = service.invocation(&readonly, &input(true, ""))?;
    assert_eq!(paused["probation"]["successful_calls"], 1);
    service.set_authority(CHAT, true, 2, "test")?;
    let current = app.lease()?;
    let status = service.invocation(&current, &input(true, ""))?;
    let probation = &status["probation"];
    assert_eq!(probation["calls"], 4);
    assert_eq!(probation["semantic_errors"], 1);
    assert_eq!(probation["mechanical_errors"], 1);
    assert_eq!(probation["status"], "passed");
    assert_eq!(
        service.invocation(&current, &input(true, ""))?["probation"],
        *probation
    );
    let history = service.history(CHAT, 100)?;
    assert_eq!(history["invocations"].as_array().unwrap().len(), 6);
    assert!(!history.to_string().contains("private"));
    assert_eq!(history["versions"][0]["status"], "lkg");
    Ok(())
}

#[test]
fn retirement_protects_probation_references_and_epochs_isolate_catalog_releases() -> Result<()> {
    let app = Setup::new()?;
    app.install(&app.enable()?, 7, "create", "echo")?;
    for _ in 0..9 {
        app.install(&app.lease()?, 7, "revise", "echo")?;
    }
    let service = &app.store;
    let lease = app.lease()?;
    let versions = service.history(CHAT, 100)?["versions"].clone();
    assert_eq!(
        versions
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["status"] == "garbage_collected")
            .count(),
        2
    );
    assert!(service
        .rollback(&lease, &app.slot(7), Some(1), |_| Ok(()))
        .is_err());
    service.gc(&lease, std::time::Duration::ZERO)?;
    assert_eq!(
        service.rollback(&lease, &app.slot(7), None, |_| Ok(()))?["slot_version"],
        9
    );
    let stale = app.lease()?;
    let db = Connection::open(app.root.path().join("kernel-mounts.sqlite3"))?;
    db.execute("INSERT INTO mounts SELECT chat_id,mount_revision+1,mount_revision+1,'new','build','catalog_update',0 FROM mounts
        WHERE chat_id=? ORDER BY mount_revision DESC LIMIT 1",[CHAT])?;
    assert!(service.check(&stale, false).is_err());
    assert!(service.overlays(CHAT, None)?.is_empty());
    assert!(service.active(CHAT, &app.slot(7), 9, "").is_err());
    Ok(())
}

#[test]
fn mismatched_source_or_modified_diagnostic_receipt_fails_before_publication() -> Result<()> {
    let app = Setup::new()?;
    let lease = app.enable()?;
    let draft = app.candidate(&lease, 7, "create", "echo")?;
    let db = Connection::open(app.root.path().join("kernel-mounts.sqlite3"))?;
    db.execute("UPDATE mutation_draft SET validation_json=json_set(validation_json,'$.ok',json('false')) WHERE draft_id=?",[&draft])?;
    assert!(app.store.activate(&lease, &draft, |_| Ok(())).is_err());
    let second = app.candidate(&lease, 7, "create", "echo")?;
    db.execute("UPDATE mutation_draft SET body_json=json_set(body_json,'$.source_sha256',?) WHERE draft_id=?",["2".repeat(64),second.clone()])?;
    assert!(app.store.activate(&lease, &second, |_| Ok(())).is_err());
    assert_eq!(app.lease()?.mount_revision, lease.mount_revision);
    assert!(app.store.overlays(CHAT, None)?.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn mutation_storage_refuses_links_to_unrelated_databases() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let target = tmp.path().join("other");
    std::fs::write(&target, "untouched")?;
    let path = tmp.path().join("kernel-mounts.sqlite3");
    symlink(&target, &path)?;
    assert!(Storage::open(tmp.path()).is_err());
    std::fs::remove_file(&path)?;
    std::fs::hard_link(&target, &path)?;
    assert!(Storage::open(tmp.path()).is_err());
    assert_eq!(std::fs::read_to_string(&target)?, "untouched");
    Ok(())
}

#[test]
fn retirement_clears_only_the_exact_chat_and_rolls_back_all_state_on_fault() -> Result<()> {
    let app = Setup::new()?;
    let id = app.install(&app.enable()?, 7, "create", "echo")?["draft_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lease = app.lease()?;
    let record = json!({"slot_id":app.slot(7),"draft_id":id,"version":1,"ok":false,"error":{"code":"example"}});
    app.store.invocation(&lease, &record)?;
    let neighbor = "test:second";
    app.catalog.mount(neighbor, "build", 1)?;
    app.store.observe_generation(neighbor, 1)?;
    app.store.set_authority(neighbor, true, 0, "neighbor")?;
    let second = app.store.lease(neighbor, 1, true)?;
    app.install(&second, 7, "create", "other_echo")?;
    let other = app.store.history(neighbor, 100)?;
    let before = app.store.history(CHAT, 100)?;
    let path = app.root.path().join("kernel-mounts.sqlite3");
    let db = Connection::open(&path)?;
    let tables = [
        "mutation_invocation",
        "mutation_probation",
        "mutation_failure",
        "mutation_activation",
        "mutation_version",
        "mutation_receipt",
        "mutation_draft",
        "mutation_authority",
        "mounts",
    ];
    let counts = || -> Result<usize> {
        let mut total = 0;
        for table in tables {
            total += db.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE chat_id=?"),
                [CHAT],
                |r| r.get::<_, usize>(0),
            )?;
        }
        Ok(total)
    };
    let n = counts()?;
    assert!(n >= tables.len());
    db.execute_batch(
        "CREATE TRIGGER simulate_failure BEFORE DELETE ON mutation_draft
        WHEN OLD.chat_id='test' BEGIN SELECT RAISE(ABORT,'interrupted retirement'); END;",
    )?;
    assert!(app.catalog.retire_chat(CHAT).is_err());
    assert_eq!(counts()?, n);
    assert_eq!(app.store.history(CHAT, 100)?, before);
    app.store.check(&lease, true)?;
    assert!(app.catalog.peek(CHAT).is_ok());
    db.execute_batch("DROP TRIGGER simulate_failure;")?;
    let restarted = Catalog::open(app.root.path(), vec![])?;
    assert_eq!(restarted.retire_chat(CHAT)?, n);
    assert_eq!(counts()?, 0);
    assert!(app.store.check(&lease, false).is_err());
    assert!(app.store.invocation(&lease, &record).is_err());
    assert!(app.store.draft(CHAT, &id).is_err());
    assert!(app.store.active_for(&lease, &app.slot(7), 1, "").is_err());
    assert!(app.propose(&lease, 8, "create", "late").is_err());
    assert!(app.store.set_authority(CHAT, true, 0, "late").is_err());
    assert!(app.store.observe_generation(CHAT, GENERATION + 1).is_err());
    assert!(app.catalog.mount(CHAT, "build", GENERATION + 1).is_err());
    assert!(restarted
        .structural_rebase(CHAT, app.catalog.release_id(), lease.mount_revision)
        .is_err());
    let reopened = Storage::open(app.root.path())?;
    assert!(reopened.set_authority(CHAT, true, 0, "late").is_err());
    assert!(reopened.observe_generation(CHAT, 1).is_err());
    assert_eq!(app.catalog.retire_chat(CHAT)?, 0);
    assert_eq!(counts()?, 0);
    assert_eq!(reopened.history(neighbor, 100)?, other);
    assert!(reopened.lease(neighbor, 1, true).is_ok());
    assert!(reopened.authority(neighbor)?["operator_allowed"] == true);
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM catalog_retired_chat WHERE chat_id=?",
            [CHAT],
            |r| r.get::<_, usize>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn catalog_rebase_discards_old_drafts_atomically_and_preserves_existing_user_choice() -> Result<()>
{
    let app = Setup::new()?;
    let lease = app.enable()?;
    app.install(&lease, 7, "create", "echo")?;
    let lease = app.lease()?;
    let pending = app.propose(&lease, 8, "create", "proposed")?;
    let authority = app.store.authority(CHAT)?;
    let next = Catalog::open(
        app.root.path(),
        vec![json!({"category_id":"build","alias":"read_file","schema_revision":"next"})],
    )?;
    let old = app.catalog.release_id();
    let db = Connection::open(app.root.path().join("kernel-mounts.sqlite3"))?;
    db.execute_batch("CREATE TRIGGER block_rebase BEFORE INSERT ON mounts
        WHEN NEW.reason='explicit_structural_rebase' BEGIN SELECT RAISE(ABORT,'test interrupted'); END;")?;
    assert!(next
        .structural_rebase(CHAT, old, lease.mount_revision)
        .is_err());
    assert_eq!(app.store.draft(CHAT, &pending)?["status"], "draft");
    app.store.check(&lease, true)?;
    db.execute_batch("DROP TRIGGER block_rebase;")?;
    let changed = next.structural_rebase(CHAT, old, lease.mount_revision)?;
    assert_eq!(changed["changed"], true);
    assert!(changed["discarded_rows"].as_u64().unwrap() > 1);
    assert_eq!(app.store.authority(CHAT)?, authority);
    assert!(app.store.draft(CHAT, &pending).is_err());
    assert!(app.store.check(&lease, true).is_err());
    assert!(next
        .structural_rebase(CHAT, old, lease.mount_revision)
        .is_err());
    let revision = changed["mount_revision"].as_u64().unwrap();
    assert_eq!(
        next.structural_rebase(CHAT, next.release_id(), revision)?["changed"],
        false
    );
    assert_eq!(app.store.authority(CHAT)?, authority);
    Ok(())
}

#[test]
fn legacy_overlay_rebase_does_not_copy_permissions_or_write_old_profile() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("astb.sqlite3");
    let legacy = Connection::open(&path)?;
    legacy.execute_batch("CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY,lifecycle_state TEXT,
        action_surface TEXT,trust_profile TEXT,selected_category_id TEXT,mount_revision INTEGER,kernel_generation INTEGER,
        catalog_release_id TEXT,mutation_write_enabled INTEGER,mutation_authority_revision INTEGER,overlay_revision INTEGER);
        INSERT INTO astb_chat_runtime VALUES('test','active','trusted-local.v1','trusted-local.v1','build',7,3,'',1,4,2);")?;
    drop(legacy);
    let bytes = std::fs::read(&path)?;
    let store = Storage::open(root.path())?;
    let catalog = Catalog::open(root.path(), vec![])?;
    let status = catalog.peek(CHAT)?;
    assert_eq!(status["rebase_required"], true);
    assert_eq!(status["rebase_hint"]["expected_release_id"], "");
    assert!(catalog.select(CHAT, "operate").is_err());
    let fresh = catalog.structural_rebase(CHAT, "", 7)?;
    assert_eq!(fresh["mount_revision"], 8);
    assert_eq!(catalog.peek(CHAT)?["rebase_required"], false);
    assert_eq!(store.authority(CHAT)?["write_enabled"], false);
    assert_eq!(std::fs::read(&path)?, bytes);
    Ok(())
}
