use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use tempfile::tempdir;
use variant1_runtime::artifacts::{ArtifactStore, ExportCancellation};
use variant1_runtime::execution_store::ExecutionArtifacts;

fn blob(root: &Path, artifact_ref: &str) -> PathBuf {
    let hash = artifact_ref.strip_prefix("artifact://sha256/").unwrap();
    root.join(&hash[..2]).join(&hash[2..4]).join(hash)
}

#[test]
fn python_json_and_manifest_hashes_round_trip_through_legacy_grants() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let db_path = root.join("artifact-grants.sqlite3");
    // Captured from ContentAddressedArtifactStore with created_at pinned to 123.0.
    let digest = "c192744f6acd52a1e46315a65af361d4223a8f76e7890fa6a78dc8aace4e7f9f";
    let artifact_ref = format!("artifact://sha256/{digest}");
    let raw = r#"{"unicode":"नमस्ते 🌏","values":[-0.0,1e-07,1e-05,1e+16,115792089237316195423570985008687907853269984665640564039457584007913129639936]}"#;
    let target = blob(root, &artifact_ref);
    fs::create_dir_all(target.parent().unwrap())?;
    fs::write(&target, raw)?;
    let before = target.metadata()?.modified()?;
    let db = Connection::open(&db_path)?;
    db.execute_batch("CREATE TABLE artifact_grant (
        scope TEXT NOT NULL, ref TEXT NOT NULL, sha256 TEXT NOT NULL, bytes INTEGER NOT NULL,
        media_type TEXT NOT NULL, kind TEXT NOT NULL, created_at REAL NOT NULL, PRIMARY KEY(scope,ref));")?;
    db.execute("INSERT INTO artifact_grant VALUES ('raw-chat',?,?,150,'application/json','kernel_cell_result',123.0)",params![artifact_ref,digest])?;
    drop(db);
    let store = ArtifactStore::open(root)?;
    assert_eq!(store.stat(&artifact_ref, None, true)?.created_at, 123.0);
    let input: Value = serde_json::from_str(raw)?;
    assert_eq!(
        store.put_json(&input, "kernel_cell_result", "raw-chat")?,
        artifact_ref
    );
    assert_eq!(target.metadata()?.modified()?, before);
    assert_eq!(
        store.read_bytes_scoped(&artifact_ref, "raw-chat")?,
        raw.as_bytes()
    );
    let manifest = store.manifest("raw-chat", 200, "", true)?;
    assert_eq!(
        manifest.digest,
        "e6376e9842c52f7f3db76c40c2c0de84bebeab1f90b23c30ba980fa7a42361b1"
    );
    assert_eq!(
        serde_json::to_value(&manifest)?["items"][0]["ref"],
        artifact_ref
    );
    Ok(())
}

#[test]
fn every_semantic_grant_survives_dedup_and_reopen() -> Result<()> {
    let dir = tempdir()?;
    let store = ArtifactStore::open(dir.path())?;
    let execution: &dyn ExecutionArtifacts = &store;
    let first = execution.put_bytes(b"payload", "audio/wav", "voice", "scope-a")?;
    let second = store.put_bytes(b"payload", "image/png", "image", "scope-b")?;
    let third = store.put_bytes(b"payload", "application/json", "pointer", "scope-b")?;
    assert_eq!(first, second);
    assert_eq!(first, third);
    assert_eq!(execution.read_bytes_scoped(&first, "scope-a")?, b"payload");
    assert_eq!(store.stat(&first, None, false)?.kind, "voice");
    drop(store);
    let store = ArtifactStore::open(dir.path())?;
    assert_eq!(
        store
            .stat_semantic(&first, "scope-b", "image/png", "image")?
            .bytes,
        7
    );
    assert!(store
        .stat_semantic(&first, "scope-a", "image/png", "image")
        .is_err());
    assert_eq!(store.list_scope("scope-b", 20, "pointer")?.len(), 1);
    assert_eq!(store.list_scope("scope-b", 20, "")?.len(), 2);
    assert_eq!(store.manifest("scope-b", 20, "", true)?.count, 1);
    assert!(store.grant(&first, "target", Some("wrong")).is_err());
    assert!(store.grant(&first, "", None).is_err());
    assert!(store.read_bytes_scoped(&first, "target").is_err());
    assert!(store.read_bytes_scoped(&first, "   ").is_err());
    let granted = store.grant(&first, " target ", Some("scope-a"))?;
    assert_eq!(granted.scope, "target");
    assert_eq!(granted.media_type, "audio/wav");
    assert_eq!(store.read_bytes_bounded(&first, "target", 7)?, b"payload");
    assert!(store.read_bytes_bounded(&first, "target", 6).is_err());
    for invalid in [
        "../secret",
        "artifact://sha256/../secret",
        &first.to_uppercase(),
        &format!("{first}/a"),
    ] {
        assert!(store.stat(invalid, None, false).is_err());
    }
    Ok(())
}

#[test]
fn object_only_writes_require_an_explicit_grant_and_manifests_page_by_ref() -> Result<()> {
    let dir = tempdir()?;
    let store = ArtifactStore::open(dir.path())?;
    let mut refs = Vec::new();
    for value in ["alpha", "bravo", "charlie", "delta"] {
        let key = store.put_text(value, "note", "")?;
        assert!(store.read_bytes_scoped(&key, "scope").is_err());
        store.grant(&key, "scope", None)?;
        refs.push(key);
    }
    refs.sort();
    let page = store.manifest("scope", 2, "", false)?;
    assert_eq!(page, store.manifest("scope", 2, "", true)?);
    assert!(page.has_more);
    assert_eq!(page.items[0].artifact_ref, refs[0]);
    assert_eq!(page.next_after_ref, refs[1]);
    let next = store.manifest("scope", 5000, &page.next_after_ref, true)?;
    assert_eq!(next.items[0].artifact_ref, refs[2]);
    assert_eq!(next.items[1].artifact_ref, refs[3]);
    assert_eq!(next.next_after_ref, "");
    assert!(!next.has_more);
    assert!(store.manifest("scope", 2, "not-a-ref", false).is_err());
    Ok(())
}

#[test]
fn file_ingest_and_export_are_bounded_verified_and_atomic() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("cas");
    let store = ArtifactStore::open(&root)?;
    let file = dir.path().join("upload.bin");
    let bytes = (0..=255).cycle().take(250_000).collect::<Vec<u8>>();
    fs::write(&file, &bytes)?;
    assert!(store.put_file(&file, "", "file", "s", 10).is_err());
    assert!(store.manifest("s", 1, "", false)?.items.is_empty());
    let key = store.put_file(&file, "", "file", "s", 250_000)?;
    let target = dir.path().join("out").join("saved.bin");
    assert!(store.export_to(&key, "other", &target, false).is_err());
    assert!(!target.exists());
    let receipt = store.export_to(&key, "s", &target, false)?;
    assert_eq!(receipt.bytes, 250_000);
    assert_eq!(fs::read(&target)?, bytes);
    assert!(receipt.verified);
    fs::write(&target, b"winner")?;
    assert!(store.export_to(&key, "s", &target, false).is_err());
    let cancelled = ExportCancellation::default();
    cancelled.cancel();
    assert!(store
        .export_cancellable(&key, "s", &target, true, &cancelled)
        .is_err());
    let object = blob(&root, &key);
    assert!(store.export_to(&key, "s", &object, true).is_err());
    fs::write(&object, vec![7; bytes.len()])?;
    assert!(store.export_to(&key, "s", &target, true).is_err());
    assert_eq!(fs::read(&target)?, b"winner");
    assert_eq!(fs::read_dir(target.parent().unwrap())?.count(), 1);
    assert!(store.read_bytes_scoped(&key, "s").is_err());
    assert!(store.grant(&key, "other", Some("s")).is_err());
    assert_eq!(store.put_bytes(&bytes, "", "file", "s")?, key);
    store.export_to(&key, "s", &target, true)?;
    assert_eq!(fs::read(&target)?, bytes);
    Ok(())
}

#[test]
fn concurrent_publication_has_a_single_winner_without_overwrite() -> Result<()> {
    let dir = tempdir()?;
    let store = Arc::new(ArtifactStore::open(dir.path().join("cas"))?);
    let barrier = Arc::new(Barrier::new(4));
    let target = dir.path().join("export");
    let workers = (0..4)
        .map(|i| {
            let (store, barrier, target) = (store.clone(), barrier.clone(), target.clone());
            std::thread::spawn(move || {
                let scope = format!("writer-{i}");
                barrier.wait();
                let key = store
                    .put_bytes(b"same bytes", "", "payload", &scope)
                    .unwrap();
                assert_eq!(
                    store.read_bytes_scoped(&key, &scope).unwrap(),
                    b"same bytes"
                );
                store.export_to(&key, &scope, &target, false).is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|won| *won)
            .count(),
        1
    );
    assert_eq!(fs::read(target)?, b"same bytes");
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_redirect_database_shards_objects_sources_or_exports() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempdir()?;
    let root = dir.path().join("cas");
    let outside = dir.path().join("other");
    fs::create_dir_all(&outside)?;
    let file = outside.join("secret");
    fs::write(&file, b"secret")?;
    fs::create_dir_all(&root)?;
    let db = root.join("artifact-grants.sqlite3");
    symlink(&file, &db)?;
    assert!(ArtifactStore::open(&root).is_err());
    fs::remove_file(&db)?;
    let store = ArtifactStore::open(&root)?;
    let digest = format!("{:x}", Sha256::digest(b"secret"));
    let shard = root.join(&digest[..2]);
    symlink(&outside, &shard)?;
    assert!(store.put_bytes(b"secret", "", "", "scope").is_err());
    assert_eq!(fs::read_dir(&outside)?.count(), 1);
    fs::remove_file(shard)?;
    let key = store.put_bytes(b"secret", "", "", "scope")?;
    let dest = dir.path().join("out");
    symlink(&file, &dest)?;
    assert!(store.export_to(&key, "scope", &dest, true).is_err());
    assert!(store.put_file(&dest, "", "", "scope", 100).is_err());
    let object = blob(&root, &key);
    fs::remove_file(&object)?;
    symlink(&file, &object)?;
    assert!(store.read_bytes_scoped(&key, "scope").is_err());
    assert!(store.put_bytes(b"secret", "", "", "scope").is_err());
    assert_eq!(fs::read(&file)?, b"secret");
    Ok(())
}

#[test]
fn native_file_handles_reject_traversal_and_do_not_replace_existing_targets() -> Result<()> {
    use std::io::{Read, Write};
    use variant1_runtime::artifacts::files::{Directory, Stage};
    let root = tempdir()?;
    let scope = Directory::open(&root.path().join("scope"), true)?;
    fs::write(root.path().join("private.txt"), "private")?;
    let private = root.path().join("private.txt");
    for invalid in [
        "",
        "..",
        ".",
        "../private.txt",
        "a/b",
        "a/",
        "./a",
        "a\0",
        private.to_str().unwrap(),
    ] {
        assert!(scope.read(invalid).is_err(), "{invalid}");
        assert!(scope.child(invalid, true).is_err(), "{invalid}");
        let mut stage = Stage::new(&scope)?;
        stage.writer().write_all(b"bad")?;
        assert!(
            stage.publish(&scope, invalid.as_ref(), true).is_err(),
            "{invalid}"
        );
    }
    let mut stage = Stage::new(&scope)?;
    stage.writer().write_all(b"good")?;
    stage.publish(&scope, "safe.txt".as_ref(), false)?;
    let mut collision = Stage::new(&scope)?;
    collision.writer().write_all(b"stale")?;
    assert!(collision
        .publish(&scope, "safe.txt".as_ref(), false)
        .is_err());
    let mut saved = String::new();
    scope.read("safe.txt")?.read_to_string(&mut saved)?;
    assert_eq!(saved, "good");
    assert_eq!(fs::read_to_string(private)?, "private");
    assert_eq!(fs::read_dir(&scope.path)?.count(), 1);
    Ok(())
}

#[test]
fn retiring_one_exact_scope_revokes_all_semantics_and_never_deletes_shared_objects() -> Result<()> {
    let root = tempdir()?;
    let cas = root.path().join("cas");
    let target = "chat_1%";
    let neighbor = "chat_1%:child";
    let store = ArtifactStore::open(&cas)?;
    let stale = ArtifactStore::open(&cas)?;
    let shared = store.put_bytes(b"shared", "text/plain", "first", target)?;
    assert_eq!(
        store.put_bytes(b"shared", "text/plain", "second", target)?,
        shared
    );
    let single = store.put_text("only one owner", "note", target)?;
    for scope in [
        neighbor,
        "chatA1a",
        "workspace:chat_1%",
        "execution:process:chat_1%",
    ] {
        store.grant(&shared, scope, Some(target))?;
    }
    for invalid in ["", "  ", " chat_1%", "chat_1%\n", "chat_1%\0"] {
        assert!(store.retire_scope(invalid).is_err());
    }
    assert_eq!(store.list_scope(target, 20, "")?.len(), 3);
    assert_eq!(store.retire_scope(target)?, 3);
    assert_eq!(stale.retire_scope(target)?, 0);
    assert!(stale
        .stat_semantic(&shared, target, "text/plain", "first")
        .is_err());
    assert!(stale.grant(&shared, "new-owner", Some(target)).is_err());
    assert!(stale.grant(&shared, target, None).is_err());
    assert!(stale.grant(&shared, target, Some(neighbor)).is_err());
    assert!(stale.put_text("late", "late", target).is_err());
    let late = format!("artifact://sha256/{:x}", Sha256::digest(b"late"));
    assert!(!blob(&cas, &late).exists());
    let input = root.path().join("late.txt");
    fs::write(&input, b"late")?;
    assert!(stale.put_file(&input, "", "late", target, 4096).is_err());
    assert!(stale
        .export_to(&shared, target, root.path().join("copy"), false)
        .is_err());
    assert!(!root.path().join("copy").exists());
    drop(store);
    drop(stale);
    let reopened = ArtifactStore::open(&cas)?;
    assert!(reopened.manifest(target, 50, "", true)?.items.is_empty());
    assert!(reopened.read_bytes_scoped(&single, target).is_err());
    assert!(reopened
        .put_bytes(b"shared", "text/plain", "first", target)
        .is_err());
    assert!(reopened.grant(&shared, " chat_1% ", None).is_err());
    assert!(reopened.list_scope("new-owner", 20, "")?.is_empty());
    for scope in [
        neighbor,
        "chatA1a",
        "workspace:chat_1%",
        "execution:process:chat_1%",
    ] {
        assert_eq!(reopened.read_bytes_scoped(&shared, scope)?, b"shared");
    }
    assert!(reopened.stat(&single, None, true).is_ok());
    assert!(reopened.stat(&shared, None, true).is_ok());
    let db = Connection::open(cas.join("artifact-grants.sqlite3"))?;
    for table in ["artifact_grant", "artifact_semantic_grant"] {
        assert_eq!(
            db.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE scope=?"),
                [target],
                |r| r.get::<_, usize>(0)
            )?,
            0
        );
        assert!(db.execute(&format!("INSERT OR IGNORE INTO {table}(scope,ref,sha256,bytes,media_type,kind,created_at)
            SELECT ?,ref,sha256,bytes,media_type,kind,created_at FROM artifact_object WHERE ref=?"),params![target,shared]).is_err());
        assert!(db
            .execute(
                &format!("UPDATE {table} SET scope=? WHERE scope=?"),
                params![target, neighbor],
            )
            .is_err());
    }
    assert_eq!(reopened.retire_scope("empty")?, 0);
    assert!(reopened.put_text("denied", "late", "empty").is_err());
    Ok(())
}

#[test]
fn retirement_fault_rolls_back_and_retry_after_reopen_removes_legacy_grants() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("artifact-grants.sqlite3");
    let store = ArtifactStore::open(root.path())?;
    let key = store.put_text("owned", "note", "owner")?;
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TRIGGER simulated_abort BEFORE DELETE ON artifact_grant
        WHEN OLD.scope='owner' BEGIN SELECT RAISE(ABORT,'interrupted retirement'); END;",
    )?;
    assert!(store.retire_scope("owner").is_err());
    drop(db);
    drop(store);
    let reopened = ArtifactStore::open(root.path())?;
    assert_eq!(reopened.read_bytes_scoped(&key, "owner")?, b"owned");
    let db = Connection::open(&path)?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM artifact_retired_scope", [], |r| {
            r.get::<_, usize>(0)
        })?,
        0
    );
    db.execute_batch("DROP TRIGGER simulated_abort;")?;
    assert_eq!(reopened.retire_scope("owner")?, 1);
    drop(reopened);
    drop(db);
    let settled = ArtifactStore::open(root.path())?;
    assert_eq!(settled.retire_scope("owner")?, 0);
    assert!(settled.read_bytes_scoped(&key, "owner").is_err());
    Ok(())
}
