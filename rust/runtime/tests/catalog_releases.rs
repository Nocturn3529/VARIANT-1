use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use variant1_runtime::{
    artifacts::ArtifactStore,
    bridge::Cancellation,
    catalog::{Catalog, CatalogReleases},
    mutation::{lifecycle::Authoring, storage::Storage},
    mutation_worker::MutationWorkerClient,
};

const CHAT: &str = "fixture";
const ACTOR: &str = "test-operator";
const SOURCE: &str = "def run(arguments):\n    return tools.read_file(arguments['path']).upper()";

fn descriptor() -> Value {
    json!({"category_id":"build","position":1,"status":"seed","alias":"read_file",
        "signature":"read_file(path)","description":"Read a file","effect_class":"read",
        "params":{"path":{"type":"string","required":true}}})
}

fn profile() -> Value {
    json!({"models":["local-fixture"],"profile":"disclosure.topk.v1"})
}

fn held_out() -> Value {
    json!({"cases":[
        {"arguments":{"path":"held-a"},"mocks":{"read_file":"private-first"},"expected":"PRIVATE-FIRST"},
        {"arguments":{"path":"held-b"},"mocks":{"read_file":"private-second"},"expected":"PRIVATE-SECOND"}
    ],"baseline_passes":0,"held_out":true,"oracle_digest":"oracle-sha256-test","evaluator_version":"fixture.replay.v1"})
}

fn approval() -> Value {
    json!({"security_report":{"status":"passed","diagnostics":"private-security"},
        "canary_report":{"status":"passed","suite":"private-canary"},
        "compatibility":profile(),"approval_note":"private-approval","evaluator_version":"fixture.approval.v1"})
}

struct Fixture {
    root: tempfile::TempDir,
    catalog: Catalog,
    storage: Storage,
    service: CatalogReleases,
    worker: MutationWorkerClient,
    artifacts: Arc<ArtifactStore>,
    id: String,
}

impl Fixture {
    async fn open() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        if !app
            .join(if cfg!(windows) {
                "backend/.venv/Scripts/python.exe"
            } else {
                "backend/.venv/bin/python"
            })
            .is_file()
        {
            eprintln!("Skipping live release replay without the backend CPython environment");
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let worker = MutationWorkerClient::source(app, &root.path().join("workers"))?;
        let catalog = Catalog::open(root.path(), vec![descriptor()])?;
        catalog.mount(CHAT, "build", 1)?;
        let storage = Storage::open(root.path())?;
        storage.observe_generation(CHAT, 1)?;
        storage.set_authority(CHAT, true, 0, ACTOR)?;
        let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
        let service = CatalogReleases::open(&catalog, worker.clone(), artifacts.clone(), ACTOR)?;
        let mut slots = vec![
            descriptor(),
            json!({"category_id":"build","position":7,"status":"vacant"}),
        ];
        for slot in &mut slots {
            slot["slot_id"] = format!("{}/build/{}", catalog.release_id(), slot["position"]).into();
        }
        let author = Authoring::new(storage.clone(), worker.clone(), artifacts.clone(), slots);
        let receipt=author.execute(&storage.lease(CHAT,1,true)?,"propose_activate",&json!({
            "kind":"create","slot":"7","alias":"upper_path","purpose":"Upper-case a test read",
            "schema":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]},
            "source":SOURCE,"tests":[{"arguments":{"path":"example"},"mocks":{"read_file":"example"},"expected":"EXAMPLE"}]
        }),&[root.path().to_string_lossy().into_owned()],Arc::new(|_|Ok(())),&Cancellation::default()).await?;
        let id = receipt["draft_id"].as_str().unwrap().to_owned();
        Ok(Some(Self {
            root,
            catalog,
            storage,
            service,
            worker,
            artifacts,
            id,
        }))
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.root.path().join("kernel-mounts.sqlite3"),
        )?)
    }

    fn another(&self, actor: &str) -> Result<CatalogReleases> {
        let catalog = Catalog::open(self.root.path(), vec![descriptor()])?;
        CatalogReleases::open(&catalog, self.worker.clone(), self.artifacts.clone(), actor)
    }

    async fn replay(&self, request: &Value) -> Result<Value> {
        self.service
            .replay(CHAT, &self.id, request, &Cancellation::default())
            .await
    }

    fn publish(&self) -> Result<Value> {
        self.service.approve_e4(CHAT, &self.id, &approval())?;
        self.service.publish_capsule(CHAT, &self.id, &profile())
    }
}

#[tokio::test]
async fn offline_evidence_and_real_mock_replay_leave_the_native_chat_unchanged() -> Result<()> {
    let Some(f) = Fixture::open().await? else {
        return Ok(());
    };
    assert_eq!(
        f.service.extract_episode(CHAT, &f.id)?["levels"],
        json!(["E0", "E1"])
    );
    let lease = f.storage.lease(CHAT, 1, false)?;
    for call in 0..2 {
        f.storage.invocation(
            &lease,
            &json!({"slot_id":format!("{}/build/7",lease.catalog_release_id),
            "version":1,"draft_id":f.id,"ok":true,"result":call,"duration_ms":1.2}),
        )?;
    }
    let episode = f.service.extract_episode(CHAT, &f.id)?;
    assert_eq!(episode["levels"], json!(["E0", "E1", "E2"]));
    assert_eq!(episode["evidence"][2]["public"]["invocation_count"], 2);
    let before = f.storage.draft(CHAT, &f.id)?;
    let mounted = f.catalog.peek(CHAT)?;
    assert_eq!(before["status"], "active");
    assert!(f.service.extract_episode("other", &f.id).is_err());
    let report = f.replay(&held_out()).await?;
    assert_eq!(report["status"], "passed");
    assert_eq!(report["promotion_eligible"], true);
    assert_eq!(report["execution_mode"], "same_user");
    assert_eq!(report["uplift"], 2);
    let published = f.publish()?;
    assert_eq!(published["live_catalog_pointer_changed"], false);
    assert_eq!(published["status"], "approved_unselected");
    assert_eq!(
        f.service.publish_capsule(CHAT, &f.id, &profile())?,
        published
    );
    let reference = published["artifact_ref"].as_str().unwrap();
    assert!(f.artifacts.read_bytes_scoped(reference, CHAT).is_err());
    let operator = ArtifactStore::open(f.root.path().join("catalog-releases"))?;
    let capsule: Value =
        serde_json::from_slice(&operator.read_bytes_scoped(reference, "astb.foundry.releases")?)?;
    let evidence_ref = format!(
        "artifact://sha256/{}",
        report["evidence"]["payload_sha256"].as_str().unwrap()
    );
    assert!(operator
        .read_bytes_scoped(&evidence_ref, "astb.foundry.private")
        .is_ok());
    for colliding_chat in ["astb.foundry.releases", "astb.foundry.private"] {
        let mount = f.catalog.mount(colliding_chat, "build", 1)?;
        assert!(!mount.document.to_string().contains("catalog-releases"));
        assert!(f.artifacts.list_scope(colliding_chat, 20, "")?.is_empty());
        assert!(f
            .artifacts
            .read_bytes_scoped(reference, colliding_chat)
            .is_err());
        assert!(f
            .artifacts
            .read_bytes_scoped(&evidence_ref, colliding_chat)
            .is_err());
    }
    assert_eq!(capsule["source"], SOURCE);
    assert_eq!(capsule["dependencies"], before["dependencies"]);
    assert_eq!(capsule["compatibility"], profile());
    let status = f.service.status(CHAT, &f.id, 99)?;
    assert_eq!(status["evidence"].as_array().unwrap().len(), 7);
    assert_eq!(status["live_catalog_pointer_mutable_from_foundry"], false);
    for secret in [
        "def run(",
        "private-first",
        "private-second",
        "private-security",
        "private-canary",
        "private-approval",
        "cases_ref",
        "payload_ref",
    ] {
        assert!(!status.to_string().contains(secret));
    }
    assert_eq!(f.service.status("other", "", 100)?["evidence"], json!([]));
    assert_eq!(
        f.catalog.release_status(CHAT, &f.id, 100)?["evidence"],
        json!([])
    );
    assert_eq!(f.storage.draft(CHAT, &f.id)?, before);
    assert_eq!(f.catalog.peek(CHAT)?, mounted);
    assert!(!f.root.path().join("astb.sqlite3").exists());
    Ok(())
}

#[tokio::test]
async fn approval_binds_the_latest_successful_replay_source_authority_and_operator() -> Result<()> {
    let Some(f) = Fixture::open().await? else {
        return Ok(());
    };
    assert!(f.another(" ").is_err());
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    assert!(f.service.approve_e4(CHAT, &f.id, &approval()).is_err());
    for (key, value) in [
        ("held_out", json!(false)),
        ("cases", json!([])),
        ("cases", json!([{"arguments":{}}])),
        ("oracle_digest", json!("")),
        ("oracle_content", json!("private")),
        ("baseline_passes", json!("invalid")),
    ] {
        let mut request = held_out();
        request[key] = value;
        assert!(f.replay(&request).await.is_err());
    }
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(f
        .service
        .replay(CHAT, &f.id, &held_out(), &cancel)
        .await
        .is_err());
    assert_eq!(f.service.status(CHAT, &f.id, 20)?["evidence"], json!([]));
    let mut no_gain = held_out();
    no_gain["baseline_passes"] = json!(2);
    let failed = f.replay(&no_gain).await?;
    assert_eq!(failed["promotion_eligible"], false);
    assert_eq!(failed["uplift"], 0);
    assert!(f.service.approve_e4(CHAT, &f.id, &approval()).is_err());
    f.replay(&held_out()).await?;
    for (key, value) in [
        ("security_report", json!({"status":"failed"})),
        ("canary_report", json!({"status":"pending"})),
        ("approved_by", json!("forged")),
        ("approval_note", json!(" ")),
        (
            "compatibility",
            json!({"models":[],"profile":"disclosure.topk.v1"}),
        ),
        ("compatibility", json!({"models":["m"],"profile":"unknown"})),
    ] {
        let mut request = approval();
        request[key] = value;
        assert!(f.service.approve_e4(CHAT, &f.id, &request).is_err());
    }
    let review = f.service.approve_e4(CHAT, &f.id, &approval())?;
    assert_eq!(review["level"], "E4");
    assert!(f
        .another("different")?
        .publish_capsule(CHAT, &f.id, &profile())
        .is_err());
    let mut wrong = profile();
    wrong["models"][0] = "another".into();
    assert!(f.service.publish_capsule(CHAT, &f.id, &wrong).is_err());
    let mut mismatch = held_out();
    mismatch["cases"][0]["expected"] = "WRONG".into();
    assert_eq!(f.replay(&mismatch).await?["status"], "failed");
    assert!(f.service.approve_e4(CHAT, &f.id, &approval()).is_err());
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    f.replay(&held_out()).await?;
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    f.service.approve_e4(CHAT, &f.id, &approval())?;
    f.storage.set_allowed(false)?;
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    f.storage.set_allowed(true)?;
    let auth = f.storage.authority(CHAT)?;
    f.storage.set_authority(
        CHAT,
        false,
        auth["authority_revision"].as_u64().unwrap(),
        ACTOR,
    )?;
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    assert_eq!(f.service.status(CHAT, &f.id, 20)?["releases"], json!([]));
    Ok(())
}

#[tokio::test]
async fn only_verified_offline_channels_move_with_revision_and_never_resurrect_revoked_approvals(
) -> Result<()> {
    let Some(f) = Fixture::open().await? else {
        return Ok(());
    };
    let initial = f.catalog.peek(CHAT)?;
    f.replay(&held_out()).await?;
    let a = f.publish()?;
    let first = a["release_id"].as_str().unwrap();
    assert!(f.service.select_release(first, "live", 0).is_err());
    assert!(f.service.rollback("live", 0).is_err());
    assert!(f.service.rollback("candidate", 0).is_err());
    let picked = f.service.select_release(first, "candidate", 0)?;
    assert_eq!(picked["revision"], 1);
    let again = f.service.select_release(first, "candidate", 1)?;
    assert_eq!(again["revision"], 1);
    assert_eq!(again["already_selected"], true);
    assert_eq!(again["previous_release_id"], picked["previous_release_id"]);
    let b = f.publish()?;
    let second = b["release_id"].as_str().unwrap();
    assert_ne!(first, second);
    assert_eq!(b["rollback_release_id"], first);
    assert!(f.service.select_release(second, "candidate", 0).is_err());
    f.service.select_release(second, "candidate", 1)?;
    assert_eq!(f.service.rollback("candidate", 2)?["release_id"], first);
    f.service.select_release(second, "candidate", 3)?;
    f.service.select_release(second, "canary", 0)?;
    let revoke = f.service.revoke(second, "operator drill")?;
    assert_eq!(
        revoke["restored_channels"],
        json!({"candidate":first,"canary":null})
    );
    assert!(f.service.select_release(second, "candidate", 5).is_err());
    assert!(f.service.publish_capsule(CHAT, &f.id, &profile()).is_err());
    assert!(f.service.select_release(first, "canary", 0).is_err());
    assert!(f.service.rollback("candidate", 5).is_err());
    let reopened = f.another(ACTOR)?;
    let status = reopened.status("", "", 20)?;
    assert_eq!(status["pointers"].as_array().unwrap().len(), 1);
    assert_eq!(status["pointers"][0]["release_id"], first);
    assert_eq!(
        status["channel_revisions"],
        json!({"candidate":5,"canary":2})
    );
    assert_eq!(
        reopened.revoke(second, "operator drill")?["revocation_id"],
        revoke["revocation_id"]
    );
    reopened.revoke(first, "last release")?;
    let status = f.service.status("", "", 20)?;
    assert_eq!(status["pointers"], json!([]));
    assert_eq!(status["revocations"].as_array().unwrap().len(), 2);
    assert_eq!(
        status["channel_revisions"],
        json!({"candidate":6,"canary":2})
    );
    assert_eq!(f.catalog.peek(CHAT)?, initial);
    Ok(())
}

#[tokio::test]
async fn capsule_approval_cannot_be_retargeted_by_editing_public_evidence_or_draft_rows(
) -> Result<()> {
    let Some(f) = Fixture::open().await? else {
        return Ok(());
    };
    f.replay(&held_out()).await?;
    f.service.approve_e4(CHAT, &f.id, &approval())?;
    let db = f.db()?;
    for (table, column, where_clause, expression) in [
        (
            "catalog_release_evidence",
            "public_json",
            "level='E4'",
            "json_set(public_json,'$.public.approved_by','someone-else')",
        ),
        (
            "catalog_release_evidence",
            "payload_sha256",
            "level='E3'",
            "'tampered'",
        ),
        ("catalog_release_replay", "promotion_eligible", "1=1", "0"),
        (
            "mutation_draft",
            "body_json",
            "1=1",
            "json_set(body_json,'$.dependencies',json('[]'))",
        ),
        (
            "mutation_draft",
            "body_json",
            "1=1",
            "json_set(body_json,'$.source_ref','artifact://sha256/changed')",
        ),
        (
            "mutation_draft",
            "body_json",
            "1=1",
            "json_set(body_json,'$.purpose','changed')",
        ),
    ] {
        let original: rusqlite::types::Value = db.query_row(
            &format!("SELECT {column} FROM {table} WHERE {where_clause}"),
            [],
            |r| r.get(0),
        )?;
        db.execute(
            &format!("UPDATE {table} SET {column}={expression} WHERE {where_clause}"),
            [],
        )?;
        assert!(
            f.service.publish_capsule(CHAT, &f.id, &profile()).is_err(),
            "{column} {expression}"
        );
        db.execute(
            &format!("UPDATE {table} SET {column}=? WHERE {where_clause}"),
            [original],
        )?;
    }
    let fresh = f.service.publish_capsule(CHAT, &f.id, &profile())?;
    let release = fresh["release_id"].as_str().unwrap();
    db.execute(
        "UPDATE catalog_release_release SET evidence_digest='changed'",
        [],
    )?;
    assert!(f.service.select_release(release, "canary", 0).is_err());
    assert_eq!(f.service.status("", "", 10)?["pointers"], json!([]));
    f.storage.observe_generation(CHAT, 2)?;
    assert!(f.replay(&held_out()).await.is_err());
    assert!(f.service.approve_e4(CHAT, &f.id, &approval()).is_err());
    Ok(())
}

#[tokio::test]
async fn concurrent_operator_connections_cannot_overwrite_a_moved_channel() -> Result<()> {
    let Some(f) = Fixture::open().await? else {
        return Ok(());
    };
    f.replay(&held_out()).await?;
    let a = f.publish()?;
    let b = f.publish()?;
    let other = f.another("another-operator")?;
    let results = std::thread::scope(|threads| {
        let first = threads.spawn(|| {
            f.service
                .select_release(a["release_id"].as_str().unwrap(), "candidate", 0)
        });
        let second = threads
            .spawn(|| other.select_release(b["release_id"].as_str().unwrap(), "candidate", 0));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
    let final_status = other.status("", "", 20)?;
    assert_eq!(
        final_status["pointers"][0]["release_id"],
        winner["release_id"]
    );
    assert_eq!(final_status["channel_revisions"]["candidate"], 1);
    Ok(())
}

#[test]
fn legacy_evidence_remains_separate_and_never_authorizes_native_operator_actions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let legacy = root.path().join("astb.sqlite3");
    let db = Connection::open(&legacy)?;
    db.execute_batch("CREATE TABLE catalog_release_evidence(chat_id TEXT,draft_id TEXT,public_json TEXT,created_at REAL);
        CREATE TABLE catalog_release_pointer(channel TEXT,release_id TEXT,previous_release_id TEXT,revision INTEGER,updated_at REAL);
        INSERT INTO catalog_release_pointer VALUES('candidate','legacy','',8,1.0);")?;
    db.execute(
        "INSERT INTO catalog_release_evidence VALUES('fixture','draft',?,1.0)",
        [
            json!({"chat_id":CHAT,"draft_id":"draft","level":"E4","public":{"approved_by":ACTOR}})
                .to_string(),
        ],
    )?;
    drop(db);
    let bytes = std::fs::read(&legacy)?;
    let catalog = Catalog::open(root.path(), vec![])?;
    let worker = MutationWorkerClient::new(
        &root.path().join("worker"),
        vec![std::env::current_exe()?.to_string_lossy().into_owned()],
    )?;
    let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
    assert!(CatalogReleases::open(&catalog, worker.clone(), artifacts.clone(), ACTOR).is_err());
    let _storage = Storage::open(root.path())?;
    let operator = CatalogReleases::open(&catalog, worker, artifacts, ACTOR)?;
    assert_eq!(
        catalog.release_status(CHAT, "draft", 10)?["evidence"][0]["level"],
        "E4"
    );
    assert_eq!(operator.status(CHAT, "draft", 10)?["evidence"], json!([]));
    assert_eq!(operator.status(CHAT, "draft", 10)?["pointers"], json!([]));
    assert!(operator.publish_capsule(CHAT, "draft", &profile()).is_err());
    assert!(operator.select_release("legacy", "candidate", 0).is_err());
    assert!(operator.revoke("legacy", "operator test").is_err());
    assert_eq!(std::fs::read(&legacy)?, bytes);
    Ok(())
}
