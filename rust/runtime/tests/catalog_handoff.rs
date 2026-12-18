use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use variant1_runtime::{catalog::Catalog, mutation::storage::Storage};

fn catalog(root: &Path) -> Result<Catalog> {
    Catalog::open(
        root,
        vec![json!({"category_id":"build","alias":"read_file","effect_class":"read"})],
    )
}

fn peer(root: &Path) -> Result<Connection> {
    let db = Connection::open(root.join("astb.sqlite3"))?;
    db.execute_batch("CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY,lifecycle_state TEXT,action_surface TEXT,
        trust_profile TEXT,catalog_release_id TEXT,selected_category_id TEXT,mount_revision INTEGER,overlay_revision INTEGER,
        mutation_write_enabled INTEGER,mutation_authority_revision INTEGER,kernel_generation INTEGER);
        INSERT INTO astb_chat_runtime VALUES('a','active','trusted-local.v1','trusted-local.v1','','',NULL,0,0,0,1);")?;
    Ok(db)
}

fn witness(root: &Path, chat: &str) -> Result<(String, bool, String)> {
    Ok(
        Connection::open(root.join("kernel-mounts.sqlite3"))?.query_row(
            "SELECT stamp,cleared,clear_nonce FROM catalog_peer WHERE chat_id=?",
            [chat],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?,
    )
}

fn revision(view: &Value) -> u64 {
    view["mount_revision"].as_u64().unwrap()
}

#[test]
fn changed_python_policy_fences_a_saved_proxy_until_confirmed_rebase() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let storage = Storage::open(root)?;
    let peer = peer(root)?;
    let active = catalog(root)?;
    let view = active.mount("a", "build", 2)?;
    let saved = &view.document["capabilities"][0];
    assert_eq!(view.resolve(saved)?, "read_file");
    let neighbor = active.mount("other", "build", 1)?;
    storage.set_authority("a", true, 0, "old")?;
    let old = active.peek("a")?;
    assert_eq!(old["rebase_required"], false);
    peer.execute(
        "UPDATE astb_chat_runtime SET kernel_generation=12 WHERE chat_id='a'",
        [],
    )?;
    assert_eq!(view.resolve(saved)?, "read_file");
    peer.execute("UPDATE astb_chat_runtime SET mutation_authority_revision=2,mutation_write_enabled=0 WHERE chat_id='a'",[])?;
    assert!(view.resolve(saved).is_err());
    assert!(active.mount("a", "", 2).is_err());
    assert!(active.select("a", "explore").is_err());
    let next = catalog(root)?;
    let stale = next.peek("a")?;
    assert_eq!(stale["rebase_required"], true);
    assert_eq!(
        stale["catalog_release_id"],
        stale["current_catalog_release_id"]
    );
    assert!(stale["catalog_index"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["enabled"] == false));
    assert!(next
        .reset_checked("a", 2, next.release_id(), revision(&stale))
        .is_err());
    assert!(next
        .structural_rebase("a", next.release_id(), revision(&old) + 1)
        .is_err());
    let change = next.structural_rebase("a", next.release_id(), revision(&old))?;
    assert_eq!(change["changed"], true);
    assert_eq!(revision(&change), revision(&old) + 1);
    assert_eq!(storage.authority("a")?["write_enabled"], false);
    let fresh = next.mount("a", "", 3)?;
    assert!(fresh.document["selected_category_id"].is_null());
    assert_eq!(fresh.document["retained_category_ids"], json!([]));
    assert!(view.resolve(saved).is_err());
    assert_eq!(
        neighbor.resolve(&neighbor.document["capabilities"][0])?,
        "read_file"
    );
    let (stamp, cleared, nonce) = witness(root, "a")?;
    assert_eq!(nonce.len(), 32);
    assert!(cleared);
    let encoded = r#"["variant1.catalog-peer.v1","a","","",0,0,false,2]"#;
    assert_eq!(stamp, format!("{:x}", Sha256::digest(encoded.as_bytes())));
    assert_eq!(next.peek("a")?["rebase_required"], false);
    assert!(next
        .structural_rebase("a", next.release_id(), revision(&old))
        .is_err());
    assert_eq!(witness(root, "a")?.2, nonce);
    Ok(())
}

#[test]
fn a_second_change_with_the_same_revision_requires_another_preview() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = peer(root)?;
    let current = catalog(root)?;
    current.mount("a", "build", 2)?;
    let prior = current.peek("a")?;
    let update = |release: &str| {
        db.execute("UPDATE astb_chat_runtime SET catalog_release_id=?1,selected_category_id='build',mount_revision=8 WHERE chat_id='a'",params![release])
    };
    update("old-one")?;
    let before = witness(root, "a")?;
    assert!(current
        .structural_rebase("a", current.release_id(), revision(&prior))
        .is_err());
    assert_eq!(current.peek("a")?["rebase_required"], true);
    update("old-two")?;
    assert_eq!(current.peek("a")?["rebase_required"], true);
    assert!(current
        .structural_rebase("a", current.release_id(), revision(&prior))
        .is_err());
    assert_eq!(before, witness(root, "a")?);
    assert_eq!(current.peek("a")?["rebase_required"], true);
    let receipt = current.structural_rebase("a", current.release_id(), revision(&prior))?;
    let cleared = witness(root, "a")?;
    assert!(cleared.1);
    assert_eq!(current.peek("a")?["rebase_required"], false);
    current.mount("a", "", 3)?;
    current.reset_checked("a", 3, current.release_id(), revision(&receipt))?;
    assert_ne!(witness(root, "a")?.2, cleared.2);
    Ok(())
}

#[test]
fn old_mount_without_peer_state_never_imports_a_changed_selection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let first = catalog(root)?;
    first.mount("a", "build", 1)?;
    first.mount("b", "build", 1)?;
    drop(first);
    Connection::open(root.join("kernel-mounts.sqlite3"))?
        .execute_batch("DROP TABLE catalog_peer")?;
    let peer = peer(root)?;
    peer.execute(
        "UPDATE astb_chat_runtime SET selected_category_id='explore',mount_revision=1",
        [],
    )?;
    let upgraded = catalog(root)?;
    assert_eq!(upgraded.peek("a")?["rebase_required"], true);
    assert!(upgraded.mount("a", "build", 1).is_err());
    assert_eq!(upgraded.peek("b")?["rebase_required"], false);
    assert_eq!(
        upgraded.mount("b", "", 1)?.document["selected_category_id"],
        "build"
    );
    Ok(())
}

#[test]
fn frozen_legacy_activation_requires_consent_even_after_the_revision_was_reset() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = peer(root)?;
    db.execute_batch("CREATE TABLE astb_activation(chat_id TEXT,slot_id TEXT,version INTEGER,draft_id TEXT,activation_id TEXT,active INTEGER);
        INSERT INTO astb_activation VALUES('a','z',7,'draft-z','old',1), ('a','a',5,'draft-a','α',1),
        ('a','other',8,'off','inactive',0), ('neighbor','y',1,'left','untouched',1)")?;
    let current = catalog(root)?;
    let storage = Storage::open(root)?;
    assert!(storage.set_authority("a", true, 0, "old").is_err());
    assert!(current.mount("a", "build", 1).is_err());
    let before = current.peek("a")?;
    assert_eq!(before["rebase_required"], true);
    assert_eq!(before["mount_revision"], 0);
    db.execute(
        "UPDATE astb_activation SET activation_id='new' WHERE activation_id='old'",
        [],
    )?;
    assert!(current.structural_rebase("a", "", 0).is_err());
    assert_eq!(current.peek("a")?["rebase_required"], true);
    current.structural_rebase("a", "", 0)?;
    let (stamp, cleared, nonce) = witness(root, "a")?;
    let fields = r#"["variant1.catalog-peer.v1","a","","",0,0,false,0,[["a",5,"draft-a","α"],["z",7,"draft-z","new"]]]"#;
    assert!(cleared);
    assert_eq!(nonce.len(), 32);
    assert_eq!(stamp, format!("{:x}", Sha256::digest(fields.as_bytes())));
    let selection = current.mount("a", "build", 2)?;
    let reference = &selection.document["capabilities"][0];
    assert_eq!(selection.resolve(reference)?, "read_file");
    db.execute(
        "UPDATE astb_activation SET activation_id='ignored' WHERE active=0",
        [],
    )?;
    assert_eq!(selection.resolve(reference)?, "read_file");
    db.execute(
        "UPDATE astb_activation SET active=0 WHERE activation_id='new'",
        [],
    )?;
    assert!(selection.resolve(reference).is_err());
    assert_eq!(current.peek("a")?["rebase_required"], true);
    Ok(())
}

#[test]
fn silently_ignored_handoff_cannot_issue_a_mount_or_claim_a_clear() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let current = catalog(root)?;
    let db = Connection::open(root.join("kernel-mounts.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER skip BEFORE INSERT ON catalog_peer BEGIN SELECT RAISE(IGNORE); END",
    )?;
    assert!(current.mount("a", "build", 1).is_err());
    assert_eq!(revision(&current.peek("a")?), 0);
    db.execute_batch("DROP TRIGGER skip")?;
    current.mount("a", "build", 1)?;
    let old = current.peek("a")?;
    let peer = peer(root)?;
    peer.execute("UPDATE astb_chat_runtime SET mutation_write_enabled=1", [])?;
    assert_eq!(current.peek("a")?["rebase_required"], true);
    db.execute_batch(
        "CREATE TRIGGER skip BEFORE UPDATE ON catalog_peer BEGIN SELECT RAISE(IGNORE); END",
    )?;
    assert!(current
        .structural_rebase("a", current.release_id(), revision(&old))
        .is_err());
    assert_eq!(revision(&current.peek("a")?), revision(&old));
    assert!(!witness(root, "a")?.1);
    Ok(())
}
