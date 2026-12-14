use super::{receipts, snapshot, worker_runtime_id, Host, PYTHON};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command};

const MOUNTED: &str = "7aa1b233c9de";
const ASSIGNED: &str = "a01740fe58dc";

struct Fixture {
    backend: PathBuf,
    python: PathBuf,
    temp: tempfile::TempDir,
}

impl Fixture {
    async fn create() -> Result<Option<Self>> {
        let backend = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../backend")
            .canonicalize()?;
        let python = backend.join(if cfg!(windows) {
            ".venv/Scripts/python.exe"
        } else {
            ".venv/bin/python"
        });
        if !python.is_file() {
            eprintln!("Skipping Python worker review without the checkout Python environment");
            return Ok(None);
        }
        let seed = tempfile::tempdir()?;
        let host = Host::open(seed.path())?;
        let profile = host.automation()?;
        host.close().await?;
        let source: Vec<u8> =
            Connection::open(seed.path().join("data/astb/kernel-mounts.sqlite3"))?.query_row(
                "SELECT source FROM catalog_layouts WHERE release_id=?",
                [profile["catalog_release_id"].as_str().unwrap()],
                |row| row.get(0),
            )?;
        let layout: Value = serde_json::from_slice(&source)?;
        let fixture = Self {
            backend,
            python,
            temp: tempfile::tempdir()?,
        };
        let root = fixture.temp.path();
        fs::write(
            root.join("contracts.json"),
            serde_json::to_vec(&layout["bindings"])?,
        )?;
        fixture.select("build")?;
        let host = Host::open(root)?;
        for key in [ASSIGNED, MOUNTED] {
            let receipt = host.tools.worker_assignment("automation", key, None)?;
            assert_eq!(receipt["selected_category_id"], "build");
            assert_eq!(receipt["mount_revision"], 1);
            assert_eq!(receipt["runtime_id"], format!("worker:automation:{key}"));
        }
        let chat = worker_runtime_id("automation", MOUNTED)?;
        for category in ["explore", "operate"] {
            host.tools
                .select_worker(&chat, category, "automation", MOUNTED)?;
        }
        host.close().await?;
        fixture.select("explore")?;
        Ok(Some(fixture))
    }

    fn select(&self, category: &str) -> Result<()> {
        let (setup, _) = PYTHON
            .split_once("assignment=prepare_worker_surface(")
            .context("Python catalog fixture is missing its setup")?;
        let script = format!(
            r#"{setup}
for key in sys.argv[3:]:
    assignment = prepare_worker_surface(host, source='automation', key=key)
    assert assignment['runtime_id'] == 'worker:automation:' + key
    catalog.select(assignment['runtime_id'], sys.argv[2])
"#
        );
        let root = self.temp.path();
        let mut cmd = Command::new(&self.python);
        cmd.current_dir(root)
            .env_clear()
            .args(["-I", "-B", "-c", &script])
            .arg(&self.backend)
            .args([category, ASSIGNED, MOUNTED]);
        for name in ["PATH", "SYSTEMROOT", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for name in [
            "HOME",
            "USERPROFILE",
            "TMPDIR",
            "TEMP",
            "TMP",
            "VARIANT1_DATA_DIR",
            "VARIANT1_TEST_RUNTIME_ROOT",
        ] {
            cmd.env(name, root);
        }
        let output = cmd
            .env("VARIANT1_CONFIG", root.join("config"))
            .env("VARIANT1_SECRETSTORE_KEY", root.join("test.key"))
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}

#[tokio::test]
async fn python_category_drift_requires_review_and_keeps_the_effective_mount() -> Result<()> {
    let Some(fixture) = Fixture::create().await? else {
        return Ok(());
    };
    let root = fixture.temp.path();
    let profile = root.join("data/astb/astb.sqlite3");
    let original = fs::read(&profile)?;
    let host = Host::open(root)?;
    for (key, source, selected, revision) in [
        (MOUNTED, "native", "operate", 4),
        (ASSIGNED, "legacy", "explore", 2),
    ] {
        let chat = worker_runtime_id("automation", key)?;
        assert!(host
            .tools
            .worker_assignment("automation", key, None)
            .is_err());
        assert!(host
            .tools
            .select_worker(&chat, "build", "automation", key)
            .is_err());
        let mut denied = host.cell(root, &chat, "before-review")?;
        assert!(host
            .tools
            .prepare_worker(&mut denied, "", "automation", key)
            .is_err());
        let before = snapshot(root)?;
        let envelope = host.tools.automation_review(key)?;
        assert_eq!(envelope.as_object().unwrap().len(), 2);
        assert_eq!(
            envelope["review"],
            json!({
                "schema":"variant1.worker-review.v1","runtime_id":chat,
                "previous_category_id":"build","previous_mount_revision":1,
                "legacy_category_id":"explore","legacy_mount_revision":2,
                "selected_category_id":selected,"mount_revision":revision,"source":source
            })
        );
        let proof = envelope["proof"].as_str().unwrap();
        assert_eq!(proof.len(), 64);
        assert!(proof
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(snapshot(root)?, before);
        let mut altered = envelope.clone();
        altered["review"]["legacy_mount_revision"] = json!(17);
        assert!(host.tools.confirm_automation(key, &altered).is_err());
        altered = envelope.clone();
        altered["proof"] = json!("0".repeat(64));
        assert!(host.tools.confirm_automation(key, &altered).is_err());
        let sibling = if key == MOUNTED { ASSIGNED } else { MOUNTED };
        assert!(host.tools.confirm_automation(sibling, &envelope).is_err());
        assert!(host.tools.automation_review(&format!("{key}.")).is_err());
        assert!(host
            .tools
            .worker_assignment("automation", key, None)
            .is_err());
        host.tools.confirm_automation(key, &envelope)?;
        assert!(host.tools.confirm_automation(key, &envelope).is_err());
        let receipt = host.tools.worker_assignment("automation", key, None)?;
        assert_eq!(receipt["selected_category_id"], selected);
        assert_eq!(receipt["mount_revision"], revision);
        let mut request = host.cell(root, &chat, "after-review")?;
        host.tools
            .prepare_worker(&mut request, "", "automation", key)?;
        assert_eq!(request.namespace["selected_category_id"], selected);
        assert_eq!(request.namespace["worker"]["restricted"], true);
    }
    assert!(host.manager.live_inventory()?.is_empty());
    host.close().await?;
    let reopened = Host::open(root)?;
    for (key, selected) in [(MOUNTED, "operate"), (ASSIGNED, "explore")] {
        let receipt = reopened.tools.worker_assignment("automation", key, None)?;
        assert_eq!(receipt["selected_category_id"], selected);
    }
    reopened.close().await?;
    assert_eq!(fs::read(profile)?, original);
    Ok(())
}

#[tokio::test]
async fn review_rechecks_python_history_kernel_pins_and_unsettled_admissions() -> Result<()> {
    let Some(fixture) = Fixture::create().await? else {
        return Ok(());
    };
    let root = fixture.temp.path();
    let chat = worker_runtime_id("automation", MOUNTED)?;
    let host = Host::open(root)?;
    let stale = host.tools.automation_review(MOUNTED)?;
    let pin = host.manager.pin_chat(&chat)?;
    assert!(host.tools.confirm_automation(MOUNTED, &stale).is_err());
    drop(pin);
    assert!(host
        .tools
        .worker_assignment("automation", MOUNTED, None)
        .is_err());
    host.close().await?;

    fixture.select("build")?;
    let host = Host::open(root)?;
    assert!(host.tools.confirm_automation(MOUNTED, &stale).is_err());
    let current = host.tools.automation_review(MOUNTED)?;
    assert_ne!(stale["proof"], current["proof"]);
    assert_eq!(current["review"]["legacy_mount_revision"], 3);
    assert_eq!(current["review"]["legacy_category_id"], "build");
    let db = Connection::open(root.join("data/astb/astb.sqlite3"))?;
    db.execute("CREATE TEMP TABLE saved AS SELECT * FROM astb_mount_history WHERE chat_id=? AND mount_revision=2", [&chat])?;
    for change in [
        "DELETE FROM astb_mount_history WHERE chat_id=? AND mount_revision=2",
        "UPDATE astb_mount_history SET reason='explicit_reset' WHERE chat_id=? AND mount_revision=2",
        "UPDATE astb_mount_history SET catalog_release_id='another' WHERE chat_id=? AND mount_revision=2",
    ] {
        assert_eq!(db.execute(change, [&chat])?, 1);
        assert!(host.tools.automation_review(MOUNTED).is_err(), "{change}");
        assert!(host.tools.confirm_automation(MOUNTED, &current).is_err(), "{change}");
        db.execute("INSERT OR REPLACE INTO astb_mount_history SELECT * FROM saved", [])?;
    }
    drop(db);
    let mounts = Connection::open(root.join("data/astb/kernel-mounts.sqlite3"))?;
    mounts.execute(
        "CREATE TEMP TABLE saved AS SELECT * FROM catalog_peer WHERE chat_id=?",
        [&chat],
    )?;
    assert_eq!(
        mounts.execute("DELETE FROM catalog_peer WHERE chat_id=?", [&chat])?,
        1
    );
    assert!(host.tools.automation_review(MOUNTED).is_err());
    assert!(host.tools.confirm_automation(MOUNTED, &current).is_err());
    mounts.execute("INSERT INTO catalog_peer SELECT * FROM saved", [])?;
    drop(mounts);
    let returned = host.tools.automation_review(ASSIGNED)?;
    host.tools.confirm_automation(ASSIGNED, &returned)?;
    let receipt = host.tools.worker_assignment("automation", ASSIGNED, None)?;
    assert_eq!(receipt["selected_category_id"], "build");
    assert_eq!(receipt["mount_revision"], 3);
    let review = host.tools.automation_review(MOUNTED)?;
    let ledger = receipts(root)?;
    ledger.execute("INSERT INTO kernel_tool_admission VALUES ('unfinished',?,'prior-run',1,'{}','run_command','digest',0)", [&chat])?;
    assert!(host.tools.confirm_automation(MOUNTED, &review).is_err());
    assert!(host
        .tools
        .worker_assignment("automation", MOUNTED, None)
        .is_err());
    assert_eq!(super::records(&ledger, "kernel_tool_outcome")?, 0);
    drop(ledger);
    host.close().await
}

#[tokio::test]
async fn interrupted_profile_write_requires_fresh_consent_without_advancing_the_epoch_twice(
) -> Result<()> {
    let Some(fixture) = Fixture::create().await? else {
        return Ok(());
    };
    let root = fixture.temp.path();
    let chat = worker_runtime_id("automation", MOUNTED)?;
    let host = Host::open(root)?;
    let prior = host.tools.automation_review(MOUNTED)?;
    let ledger = receipts(root)?;
    ledger.execute_batch(
        "CREATE TRIGGER skip_review BEFORE UPDATE OF identity_json ON kernel_worker_profile
         BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(host.tools.confirm_automation(MOUNTED, &prior).is_err());
    assert!(host
        .tools
        .worker_assignment("automation", MOUNTED, None)
        .is_err());
    ledger.execute_batch("DROP TRIGGER skip_review")?;
    drop(ledger);
    host.close().await?;

    let recovered = Host::open(root)?;
    assert!(recovered
        .tools
        .worker_assignment("automation", MOUNTED, None)
        .is_err());
    let fresh = recovered.tools.automation_review(MOUNTED)?;
    assert_eq!(fresh["review"], prior["review"]);
    assert_ne!(fresh["proof"], prior["proof"]);
    assert!(recovered.tools.confirm_automation(MOUNTED, &prior).is_err());
    recovered.tools.confirm_automation(MOUNTED, &fresh)?;
    let receipt = recovered
        .tools
        .worker_assignment("automation", MOUNTED, None)?;
    assert_eq!(receipt["mount_revision"], 4);
    assert_eq!(receipt["selected_category_id"], "operate");
    recovered.close().await?;
    let mounts = Connection::open(root.join("data/astb/kernel-mounts.sqlite3"))?;
    let state: (u64, u64, u64) = mounts.query_row(
        "SELECT COUNT(*),MAX(mount_revision),MAX(epoch) FROM mounts WHERE chat_id=? AND mount_revision>3",
        [chat],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(state, (1, 4, 4));
    Ok(())
}

#[tokio::test]
async fn inventory_and_operator_reviews_share_an_idle_worker_without_applying_changes() -> Result<()>
{
    let Some(fixture) = Fixture::create().await? else {
        return Ok(());
    };
    let root = fixture.temp.path();
    let host = Host::open(root)?;
    // A cold review establishes the generation and opens the legacy WAL.
    let expected = host.tools.automation_review(MOUNTED)?;
    assert!(host.manager.live_inventory()?.is_empty());
    let before = snapshot(root)?;
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| -> Result<()> {
        let mut readers = Vec::new();
        for _ in 0..8 {
            readers.push(scope.spawn(|| {
                start.wait();
                host.tools.automation_review(MOUNTED)
            }));
        }
        for reader in readers {
            assert_eq!(reader.join().expect("review panicked")?, expected);
        }
        Ok(())
    })?;
    assert_eq!(snapshot(root)?, before);
    let id = worker_runtime_id("automation", MOUNTED)?;
    let pin = host.manager.pin_chat(&id)?;
    assert!(host.tools.automation_review(MOUNTED).is_err());
    drop(pin);
    host.tools.confirm_automation(MOUNTED, &expected)?;
    assert!(host.tools.confirm_automation(MOUNTED, &expected).is_err());
    host.close().await
}
