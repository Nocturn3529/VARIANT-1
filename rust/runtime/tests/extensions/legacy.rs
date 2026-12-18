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

fn python(root: &Path, script: &str) -> Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let executable = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let mut child = std::process::Command::new(executable);
    child
        .env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root.join("data"))
        .args(["-I", "-B", "-c"])
        .arg(format!(
            r#"
import json, sqlite3, sys
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from extensions.packages_v2 import create_extension_package_service, ExtensionPackageError
from extensions.runtime_v2 import create_extension_v2_runtime
data = str(Path("data").resolve())
plugins = Path("plugins").resolve()
old = plugins / "test.app-1.0.0"
new = plugins / "test.app-2.0.0"
database = Path(data) / "extensions/extensions.sqlite3"
{script}"#
        ))
        .arg(backend);
    #[cfg(windows)]
    child.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    let output = child.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "requires backend Python virtual environment"]
fn python_upgrade_and_downgrade_fence_builds_rescans_and_stale_rollback() -> Result<()> {
    round_trip(false)
}

#[test]
#[ignore = "requires backend Python virtual environment"]
fn python_first_archive_reopens_in_rust_and_python() -> Result<()> {
    round_trip(true)
}

fn round_trip(python_first: bool) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let plugins = root.join("plugins");
    let data = root.join("data");
    let old = fixture(&plugins, "test.app", "1.0.0")?;
    fs::write(old.join("requirements.lock"), "fixture-only==1.0.0")?;
    fixture(&plugins, "test.app", "2.0.0")?;
    python(
        root,
        r#"
def build(source, environment, lock):
    environment.mkdir(parents=True, exist_ok=True)
    (environment / "proof").write_text("initial environment")
    return {"mode":"fixture"}
packages = create_extension_package_service(data, environment_builder=build)
installed = packages.install(str(old))
packages.install(str(new))
packages.pin("legacy","test.app",version="1.0.0")
packages.pin("independent","test.app",version="2.0.0")
packages.dev_mount(str(old),chat_id="old-mount")
packages.dev_mount(str(new),chat_id="new-mount")
with sqlite3.connect(database) as db:
    db.execute("CREATE TABLE extension_app_source(package_id TEXT NOT NULL, package_version TEXT NOT NULL)")
    db.execute("INSERT INTO extension_app_source VALUES('test.app','1.0.0')")
Path("old.json").write_text(json.dumps(installed))
"#,
    )?;
    if python_first {
        python(
            root,
            r#"
def forbidden(*args, **kwargs):
    raise AssertionError("migration must not build or connect")
runtime = create_extension_v2_runtime(data, plugin_sources=(str(plugins),),
                                      environment_builder=forbidden, mcp_opener=forbidden)
assert not runtime.started
assert runtime.packages.retire_legacy_catalog() == []
assert runtime.packages.inspect("test.app")["version"] == "2.0.0"
with sqlite3.connect(database) as db:
    assert db.execute("SELECT package_version FROM retired_extension_app_source").fetchall() == [("1.0.0",)]
    assert db.execute("SELECT version FROM extension_retired_package_v2").fetchall() == [("1.0.0",)]
    assert db.execute("SELECT chat_id FROM extension_retired_pin_v2").fetchall() == [("legacy",)]
    assert db.execute("SELECT chat_id FROM extension_retired_dev_mount_v2").fetchall() == [("old-mount",)]
"#,
        )?;
    }
    let installed: Value = serde_json::from_slice(&fs::read(root.join("old.json"))?)?;
    let env = Path::new(installed["environment_path"].as_str().unwrap()).join("proof");
    let open = || Extensions::open(&data, "0.1.0", vec![plugins.clone()]);
    let ext = open()?;
    let before = ext.inspect("test.app", "", "")?;
    assert_eq!(before["version"], "2.0.0");
    assert_eq!(before["active"], true);
    assert!(ext.list_contributions("test.app", "old-mount")?[0]
        .get("development")
        .is_none());
    assert_eq!(
        ext.list_contributions("test.app", "new-mount")?[0]["development"],
        true
    );
    assert_eq!(count(&database(&data)?, "extension_pin_v2")?, 1);
    assert!(ext
        .install(&old, true, &|| false)
        .unwrap_err()
        .to_string()
        .contains("new version"));
    assert!(ext.rollback("test.app", "", &|| false).is_err());
    let scan = ext.rescan()?;
    assert_eq!(scan["unchanged"], 1);
    assert_eq!(scan["errors"].as_array().unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&env)?, "initial environment");
    drop(ext);
    python(
        root,
        r#"
calls = []
def forbidden(*args, **kwargs):
    calls.append("unexpected")
    raise AssertionError("no build or connection allowed")
runtime = create_extension_v2_runtime(data, plugin_sources=(str(plugins),),
                                      environment_builder=forbidden,mcp_opener=forbidden)
packages = runtime.packages
assert packages.retire_legacy_catalog() == []
assert packages.inspect("test.app")["version"] == "2.0.0"
assert packages.list_contributions("test.app", chat_id="independent")
with sqlite3.connect(database) as db:
    assert db.execute("SELECT chat_id FROM extension_pin_v2").fetchall() == [("independent",)]
    assert db.execute("SELECT chat_id FROM extension_dev_mount_v2").fetchall() == [("new-mount",)]
for operation in (lambda:packages.install(str(old)), lambda:packages.dev_mount(str(old),chat_id="bad")):
    try:
        operation()
    except ExtensionPackageError as exc:
        assert "new version" in str(exc)
    else:
        raise AssertionError("retired source accepted")
scan = runtime.rescan()
assert scan["unchanged"] == 1 and len(scan["errors"]) == 1
assert "new version" in scan["errors"][0]["error"]
assert calls == []
for operation in (lambda: packages.rollback("test.app"),lambda: packages.pin("other","test.app",version="1.0.0")):
    try:
        operation()
    except LookupError:
        pass
    else:
        raise AssertionError("retired grant resolved")
with sqlite3.connect(database) as db:
    previous = json.loads(Path("old.json").read_text())["package_digest"]
    db.execute("UPDATE extension_activation_v2 SET predecessor_digest=? WHERE package_id='test.app'",(previous,))
try:
    packages.rollback("test.app")
except ExtensionPackageError as exc:
    assert "new version" in str(exc)
else:
    raise AssertionError("stale predecessor applied")
assert packages.inspect("test.app")["version"]=="2.0.0"
assert packages.inspect("test.app")["active"]
assert calls == []
with sqlite3.connect(database) as db:
    db.execute("UPDATE extension_activation_v2 SET predecessor_digest='' WHERE package_id='test.app'")
"#,
    )?;
    assert_eq!(fs::read_to_string(&env)?, "initial environment");
    assert_eq!(open()?.inspect("test.app", "", "")?, before);
    Ok(())
}
