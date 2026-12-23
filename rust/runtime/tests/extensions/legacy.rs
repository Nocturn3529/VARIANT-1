use super::*;
use rusqlite::Connection;
use std::path::PathBuf;

fn fixture(root: &Path, id: &str, version: &str) -> Result<PathBuf> {
    let path = root.join(format!("{id}-{version}"));
    fs::create_dir_all(&path)?;
    fs::write(path.join("SKILL.md"), format!("# {id} {version}"))?;
    fs::write(path.join(MANIFEST),json!({
        "schema_version":2,"id":id,"name":id,"version":version,
        "contributes":{"skills":[{"id":id,"path":"SKILL.md"}],
            "capabilities":[{"id":format!("{id}.run"),"handler":"demo:run","effect_class":"write"}]}
    }).to_string())?;
    Ok(path)
}

fn database(root: &Path) -> Result<Connection> {
    Ok(Connection::open(
        root.join("extensions/extensions.sqlite3"),
    )?)
}

fn pointer(db: &Connection) -> Result<(String, f64)> {
    Ok(db.query_row(
        "SELECT catalog_revision,updated_at FROM extension_catalog_pointer_v2",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn count(db: &Connection, table: &str) -> Result<usize> {
    Ok(
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })?,
    )
}

fn unchanged(db: &Connection, saved: &str, live: &str) -> Result<()> {
    assert_eq!(count(db, saved)?, count(db, live)?);
    for (left, right) in [(saved, live), (live, saved)] {
        assert!(!db
            .prepare(&format!(
                "SELECT * FROM {left} EXCEPT SELECT * FROM {right}"
            ))?
            .exists([])?);
    }
    Ok(())
}

#[test]
fn mixed_catalog_archives_exact_revisions_and_preserves_independent_grants() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let plugins = root.join("plugins");
    let old = fixture(root, "old.skill", "1.0.0")?;
    let prior = fixture(&plugins, "demo.app", "1.0.0")?;
    let current = fixture(&plugins, "demo.app", "2.0.0")?;
    let pending = fixture(&plugins, "cold.plugin", "1.0.0")?;
    let independent = fixture(root, "demo.app", "3.0.0")?;
    let ext = Extensions::open(root, "0.1.0", vec![])?;
    let skill = ext.install(&old, true, &|| false)?;
    let app = ext.install(&prior, true, &|| false)?;
    let hash = app["package_digest"].as_str().unwrap();
    ext.pin("old-chat", "demo.app", "1.0.0")?;
    ext.dev_mount(&prior, "old-dev")?;
    ext.dev_mount(&independent, "new-dev")?;
    let active = ext.update(&current, &|| false)?;
    ext.pin("live", "demo.app", "2.0.0")?;
    ext.install(fixture(root, "peer.plugin", "1.0.0")?, true, &|| false)?;
    ext.pin("live", "peer.plugin", "1.0.0")?;
    ext.update(fixture(root, "peer.plugin", "2.0.0")?, &|| false)?;
    let peer = ext
        .resolved_plugins("live")?
        .into_iter()
        .find(|p| p["package_id"] == "peer.plugin")
        .unwrap();
    let env = Path::new(app["environment_path"].as_str().unwrap());
    fs::create_dir(env)?;
    fs::write(env.join("proof"), "kept")?;
    drop(PluginWorkers::open(ext)?);
    let db = database(root)?;
    let old_pointer = pointer(&db)?;
    db.execute_batch(
        "CREATE TABLE extension_skill_source(skill_key TEXT PRIMARY KEY, package_id TEXT NOT NULL);
         INSERT INTO extension_skill_source VALUES('old.skill','old.skill');
         CREATE TABLE extension_skill_usage(skill_key TEXT REFERENCES extension_skill_source(skill_key));
         INSERT INTO extension_skill_usage VALUES('old.skill');
         CREATE TABLE extension_skill_proposal(notes BLOB);
         INSERT INTO extension_skill_proposal VALUES(X'00FF');
         CREATE TABLE extension_app_source(app_id TEXT PRIMARY KEY,package_id TEXT NOT NULL,package_digest TEXT,package_version TEXT);
         CREATE TABLE extension_app_state(app_id TEXT,settings_json TEXT);
         INSERT INTO extension_app_state VALUES('demo.app','{}');"
    )?;
    db.execute(
        "INSERT INTO extension_app_source VALUES('demo.app','demo.app',?,'1.0.0')",
        [hash],
    )?;
    db.execute(
        "INSERT INTO extension_worker_operation_v2(operation_id,dedupe_key,idempotency_key,request_fingerprint,
         package_id,package_digest,contribution_id,handler,effect_class,status,arguments_json,context_json,prepared_at)
         VALUES('effect','k','k','test','demo.app',?,'demo.app.run','demo:run','write','unknown_effect','{}','{}',1)",
        [hash]
    )?;
    db.execute_batch(
        "CREATE TEMP TABLE old_packages AS SELECT * FROM extension_package_v2 WHERE
             package_id='old.skill' OR (package_id='demo.app' AND version='1.0.0');
         CREATE TEMP TABLE peer_pins AS SELECT * FROM extension_pin_v2 WHERE chat_id='live';
         CREATE TEMP TABLE peer_mounts AS SELECT * FROM extension_dev_mount_v2 WHERE chat_id='new-dev';
         CREATE TEMP TABLE live_grants AS SELECT * FROM extension_activation_v2 WHERE package_id='peer.plugin';
         CREATE TEMP TABLE events AS SELECT * FROM extension_event_v2;
         CREATE TEMP TABLE receipts AS SELECT * FROM extension_worker_operation_v2;"
    )?;
    let open = || Extensions::open(root, "0.1.0", vec![plugins.clone()]);
    let migrated = open()?;
    assert_ne!(pointer(&db)?.0, old_pointer.0);
    assert_eq!(migrated.plugins("", 10)?.len(), 2);
    assert!(migrated.inspect("cold.plugin", "", "").is_err());
    assert!(pending.join(MANIFEST).is_file());
    assert!(migrated.inspect("old.skill", "", "").is_err());
    assert!(migrated.inspect("demo.app", "1.0.0", "").is_err());
    assert!(migrated.rollback("demo.app", "", &|| false).is_err());
    assert!(migrated.rollback("demo.app", "1.0.0", &|| false).is_err());
    assert!(migrated.activate("demo.app", "", hash).is_err());
    assert!(migrated.pin("old-chat", "demo.app", "1.0.0").is_err());
    assert!(migrated.dev_mount(&prior, "old-dev").is_err());
    assert!(migrated.source_identity(&prior).is_err());
    assert!(migrated
        .install(&prior, true, &|| false)
        .unwrap_err()
        .to_string()
        .contains("new version"));
    assert_eq!(
        migrated.inspect("demo.app", "", "")?["package_digest"],
        active["package_digest"]
    );
    assert_eq!(
        migrated.list_contributions("demo.app", "new-dev")?[0]["development"],
        true
    );
    assert_eq!(
        migrated.list_contributions("demo.app", "old-dev")?[0]["package_digest"],
        active["package_digest"]
    );
    assert!(migrated.resolved_plugins("live")?.contains(&peer));
    assert_eq!(fs::read_to_string(env.join("proof"))?, "kept");
    for row in [&skill, &app] {
        assert!(Path::new(row["source_path"].as_str().unwrap())
            .join(MANIFEST)
            .is_file());
    }
    for path in [&old, &prior, &independent] {
        assert!(path.join(MANIFEST).is_file());
    }
    for (table, expected) in [
        ("extension_retired_activation_v2", 1),
        ("extension_retired_predecessor_v2", 1),
        ("extension_retired_pin_v2", 1),
        ("extension_retired_dev_mount_v2", 1),
        ("extension_retired_contribution_v2", 4),
        ("retired_extension_app_source", 1),
        ("retired_extension_app_state", 1),
        ("retired_extension_skill_source", 1),
        ("retired_extension_skill_usage", 1),
        ("retired_extension_skill_proposal", 1),
    ] {
        assert_eq!(count(&db, table)?, expected, "{table}");
    }
    let stable = pointer(&db)?;
    drop(migrated);
    let reopened = open()?;
    assert_eq!(pointer(&db)?, stable);
    for (expected, live) in [
        ("old_packages", "extension_retired_package_v2"),
        ("peer_pins", "extension_pin_v2"),
        ("peer_mounts", "extension_dev_mount_v2"),
        (
            "live_grants",
            "(SELECT * FROM extension_activation_v2 WHERE package_id='peer.plugin')",
        ),
        ("events", "extension_event_v2"),
        ("receipts", "extension_worker_operation_v2"),
    ] {
        unchanged(&db, expected, live)?;
    }
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    assert_eq!(
        reopened.rollback("peer.plugin", "", &|| false)?["version"],
        "1.0.0"
    );
    assert_eq!(
        reopened.update(&independent, &|| false)?["version"],
        "3.0.0"
    );
    Ok(())
}

#[test]
fn downgrade_cannot_silently_restore_archived_grants() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let open = || Extensions::open(root, "0.1.0", vec![]);
    let source = fixture(root, "old.skill", "1.0.0")?;
    open()?.install(&source, true, &|| false)?;
    let db = database(root)?;
    db.execute_batch(
        "CREATE TABLE extension_skill_source(package_id TEXT);
         INSERT INTO extension_skill_source VALUES('old.skill');",
    )?;
    assert!(open()?.plugins("", 10)?.is_empty());
    let before = pointer(&db)?;
    db.execute_batch(
        "INSERT INTO extension_package_v2 SELECT * FROM extension_retired_package_v2;
         INSERT INTO extension_contribution_v2 SELECT * FROM extension_retired_contribution_v2;
         INSERT INTO extension_activation_v2 SELECT * FROM extension_retired_activation_v2;",
    )?;
    assert!(open().err().unwrap().to_string().contains("archived"));
    assert_eq!(pointer(&db)?, before);
    unchanged(&db, "extension_retired_package_v2", "extension_package_v2")?;
    assert!(source.join(MANIFEST).is_file());
    Ok(())
}

#[test]
fn unsafe_retirement_rolls_back_every_row_and_legacy_table() -> Result<()> {
    for mode in [
        "ambiguous",
        "digest",
        "mount",
        "manifest",
        "foreign_key",
        "trigger",
        "ignored",
        "side_effect",
        "collision",
        "dependency",
        "missing_id",
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let ext = Extensions::open(root, "0.1.0", vec![])?;
        let installed = ext.install(fixture(root, "test.skill", "1.0.0")?, true, &|| false)?;
        let hash = installed["package_digest"].as_str().unwrap();
        ext.pin("protected", "test.skill", "")?;
        let db = database(root)?;
        db.execute_batch(
            "CREATE TABLE extension_skill_source(skill_key TEXT PRIMARY KEY,package_id TEXT,package_digest TEXT);
             INSERT INTO extension_skill_source VALUES('test.skill','test.skill',NULL);"
        )?;
        match mode {
            "ambiguous" => { ext.update(fixture(root,"test.skill","2.0.0")?,&||false)?; }
            "digest" => { db.execute("UPDATE extension_skill_source SET package_digest=?",["a".repeat(64)])?; }
            "mount" => { db.execute("INSERT INTO extension_dev_mount_v2 VALUES('other','different','unrelated',?,'{}',0)",[hash])?; }
            "manifest" => { db.execute("UPDATE extension_package_v2 SET manifest_json='{}'",[])?; }
            "foreign_key" => db.execute_batch("CREATE TABLE extension_foreign_v2(k TEXT REFERENCES extension_skill_source(skill_key))")?,
            "trigger" => db.execute_batch("CREATE TRIGGER stop_move AFTER DELETE ON extension_package_v2 BEGIN SELECT RAISE(ABORT,'blocked'); END;")?,
            "ignored" => db.execute_batch("CREATE TRIGGER skip_move BEFORE DELETE ON extension_package_v2 BEGIN SELECT RAISE(IGNORE); END;")?,
            "side_effect" => db.execute_batch("CREATE TRIGGER extra_move AFTER DELETE ON extension_package_v2 BEGIN DELETE FROM extension_event_v2; END;")?,
            "collision" => db.execute_batch("CREATE TABLE retired_extension_skill_source(name TEXT)")?,
            "dependency" => {
                let path=fixture(root,"peer.plugin","1.0.0")?;
                let file=path.join(MANIFEST);
                let mut spec:Value=serde_json::from_slice(&fs::read(&file)?)?;
                spec["dependencies"]=json!({"plugins":{"test.skill":">=1.0.0"}});
                fs::write(file,spec.to_string())?;
                ext.install(path,true,&||false)?;
            }
            _ => db.execute_batch("ALTER TABLE extension_skill_source RENAME COLUMN package_id TO wrong")?,
        }
        let before = pointer(&db)?;
        let tables = [
            "extension_skill_source",
            "extension_package_v2",
            "extension_activation_v2",
            "extension_pin_v2",
            "extension_contribution_v2",
            "extension_event_v2",
        ];
        for table in tables {
            db.execute_batch(&format!(
                "CREATE TEMP TABLE before_{table} AS SELECT * FROM {table}"
            ))?;
        }
        assert!(Extensions::open(root, "0.1.0", vec![]).is_err(), "{mode}");
        for table in tables {
            unchanged(&db, &format!("before_{table}"), table)?;
        }
        assert!(!db
            .prepare("SELECT 1 FROM sqlite_schema WHERE name='extension_retired_package_v2'")?
            .exists([])?);
        assert_eq!(pointer(&db)?, before);
        assert!(Path::new(installed["source_path"].as_str().unwrap())
            .join(MANIFEST)
            .exists());
    }
    Ok(())
}
