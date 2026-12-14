use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use variant1_runtime::artifact_tools::{self, publication, ArtifactTools, ArtifactWork};
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::catalog::Catalog;
use variant1_runtime::kernel::{CellRequest, KernelConfig, KernelManager};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn append_work(tx: &Connection, event: &Value) -> Result<Value> {
    let version = event["aggregate_version"].as_i64().unwrap();
    let id = event["aggregate_id"].as_str().unwrap();
    let key = format!("{id}-{version}");
    tx.execute(
                "INSERT INTO work_event(event_id,aggregate_kind,aggregate_id,aggregate_version,event_type,
                 scope_json,actor_kind,actor_id,idempotency_key,request_fingerprint,payload_json,created_at)
                 VALUES (?1,'artifact',?2,?3,?4,?5,'agent','agent',?6,'',?7,1.0)",
                params![key,id,version,event["event_type"].as_str(),event["scope"].to_string(),
                        event["idempotency_key"].as_str(),event["payload"].to_string()])?;
    Ok(json!({"sequence":tx.last_insert_rowid()}))
}

fn work_db(path: &Path) -> Result<(Arc<Mutex<Connection>>, ArtifactWork)> {
    let db = Connection::open(path.join("work.sqlite3"))?;
    db.execute_batch(include_str!("../../host/src/workspace/schema.sql"))?;
    let db = Arc::new(Mutex::new(db));
    let writer = db.clone();
    let callback: ArtifactWork = Arc::new(move |request| {
        let mut db = writer.lock().unwrap();
        let tx = db.transaction()?;
        let result =
            artifact_tools::versioned::apply(&tx, request, &|event| append_work(&tx, event))?;
        tx.commit()?;
        Ok(result)
    });
    Ok((db, callback))
}

struct Fixture {
    dir: TempDir,
    store: Arc<ArtifactStore>,
    catalog: Catalog,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let store = Arc::new(ArtifactStore::open(dir.path().join("cas"))?);
        let catalog = Catalog::open(dir.path(), vec![artifact_tools::descriptor()])?;
        Ok(Self {
            dir,
            store,
            catalog,
        })
    }

    fn tools(&self, chat: &str) -> Result<ArtifactTools> {
        let mount = self.catalog.mount(chat, "build", 1)?;
        ArtifactTools::new(
            self.store.clone(),
            self.dir.path(),
            chat,
            &json!({"chat_id":chat}),
            &mount.dispatch,
        )
    }
}

fn call(blob: &Value, method: &str, args: Value) -> Value {
    let payload = &blob["$variant1_handle"];
    json!({"handle":{"service":payload["service"], "kind":payload["kind"],
        "id":payload["id"], "generation":payload["generation"],"revision":payload["revision"]},
        "method":method,"arguments":args})
}

#[test]
fn blobs_and_discovery_cannot_cross_chat_grants() -> Result<()> {
    let data = Fixture::new()?;
    let tools = data.tools("owner")?;
    let other = data.tools("other")?;
    let reference =
        data.store
            .put_bytes(&STANDARD.decode(PNG)?, "image/png", "screenshot", "owner")?;
    data.store.put_text("private", "note", "other")?;
    let rows = tools.invoke(&json!({"operation":"blobs","kind":"screenshot"}), &|| false)?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let blob = &rows[0];
    let item = &blob["$variant1_handle"];
    assert_eq!(item["metadata"]["media_type"], "image/png");
    assert_eq!(item["metadata"]["blob_kind"], "screenshot");
    assert_eq!(item["metadata"]["ref"], reference);
    assert_eq!(item["metadata"]["cell_origin"]["chat_id"], "owner");
    assert_eq!(
        item["_dispatch"],
        data.catalog.mount("owner", "", 1)?.dispatch
    );
    let request = call(blob, "read_bytes", json!({}));
    assert!(artifact_tools::handles(&request));
    assert_eq!(
        tools.dispatch(&request, &|| false)?,
        json!({"$variant1_bytes":PNG})
    );
    assert!(other.dispatch(&request, &|| false).is_err());
    assert!(other.blob(&reference).is_err());
    assert!(other
        .invoke(&json!({"operation":"read_text","ref":reference}), &|| false)
        .is_err());
    let manifest = tools.invoke(&json!({"operation":"manifest","verify":true}), &|| false)?;
    assert_eq!(manifest["count"], 1);
    assert_eq!(manifest["items"][0]["ref"], reference);
    assert_eq!(manifest["scope"], "owner");
    for (key, bad) in [
        ("revision", json!(2)),
        ("generation", json!(false)),
        ("service", json!("execution")),
        ("kind", json!("artifact")),
        ("unrelated", json!("unknown")),
    ] {
        let mut forged = request.clone();
        forged["handle"][key] = bad;
        assert!(tools.dispatch(&forged, &|| false).is_err());
    }
    for invalid in [
        call(blob, "save", json!({"path":"copy","overwrite":"false"})),
        call(blob, "read_bytes", json!({"ref":reference})),
        call(blob, "read_bytes", json!({"operation":"save"})),
        call(blob, "unsupported", json!({})),
    ] {
        assert!(tools.dispatch(&invalid, &|| false).is_err());
    }
    assert!(!data.dir.path().join("copy").exists());
    Ok(())
}

#[test]
fn text_is_char_bounded_but_checks_bytes_beyond_returned_prefix() -> Result<()> {
    let data = Fixture::new()?;
    let tools = data.tools("chat")?;
    let mut payload = "🧬".repeat(17_000).into_bytes();
    payload.extend([0xfe, b'x']);
    let reference = data
        .store
        .put_bytes(&payload, "text/plain", "demo", "chat")?;
    let request = json!({"operation":"read_text","ref":reference,"max_chars":3});
    let read = tools.invoke(&request, &|| false)?;
    assert_eq!(read["text"], "🧬🧬🧬");
    assert_eq!(read["bytes"], payload.len());
    assert_eq!(read["truncated"], true);
    let whole = tools.invoke(&json!({"operation":"read_text","ref":reference}), &|| false)?;
    assert!(whole["text"].as_str().unwrap().ends_with("�x"));
    assert_eq!(whole["truncated"], false);
    for bound in [
        json!(0),
        json!(16_777_217),
        json!(payload.len() - 1),
        json!("30"),
    ] {
        assert!(tools
            .invoke(
                &json!({"operation":"read_bytes","ref":reference,"max_bytes":bound}),
                &|| false
            )
            .is_err());
    }
    let digest = reference.strip_prefix("artifact://sha256/").unwrap();
    let path = data
        .dir
        .path()
        .join("cas")
        .join(&digest[..2])
        .join(&digest[2..4])
        .join(digest);
    *payload.last_mut().unwrap() = b'y';
    fs::write(path, &payload)?;
    assert!(tools.invoke(&request, &|| false).is_err());
    assert!(tools
        .invoke(&json!({"operation":"manifest","verify":true}), &|| false)
        .is_err());
    Ok(())
}

#[test]
fn verified_save_and_receipt_lose_no_bytes_and_obey_overwrite_and_cancellation() -> Result<()> {
    let data = Fixture::new()?;
    let tools = data.tools("owner")?;
    let payload = vec![0xa5; 512 * 1024];
    let reference =
        data.store
            .put_bytes(&payload, "application/octet-stream", "download", "owner")?;
    let save = json!({"operation":"save","ref":reference,"path":"exports/Ω.bin"});
    let path = data.dir.path().join("exports/Ω.bin");
    assert!(data.tools("other")?.invoke(&save, &|| false).is_err());
    assert!(!path.exists());
    let first = tools.invoke(&save, &|| false)?;
    assert_eq!(fs::read(&path)?, payload);
    assert_eq!(first["verified"], true);
    assert_eq!(first["bytes"], payload.len());
    assert_eq!(first["schema"], "variant1.artifact-save-result.v1");
    let receipt = &first["receipt"];
    let deliver = call(receipt, "save", json!({"path":"receipt.json"}));
    assert!(data.tools("other")?.dispatch(&deliver, &|| false).is_err());
    tools.dispatch(&deliver, &|| false)?;
    let recorded: Value = serde_json::from_slice(&fs::read(data.dir.path().join("receipt.json"))?)?;
    assert_eq!(recorded["schema"], "variant1.artifact-export-receipt.v1");
    for key in ["ref", "sha256", "bytes", "verified", "destination"] {
        assert_eq!(first[key], recorded[key]);
    }
    fs::write(&path, b"original")?;
    let err = tools.invoke(&save, &|| false).unwrap_err();
    assert_eq!(
        artifact_tools::error_code(&err),
        "artifact_destination_exists"
    );
    let mut replacement = save.clone();
    replacement["overwrite"] = true.into();
    let polls = Cell::new(0);
    let cancelled = || {
        polls.set(polls.get() + 1);
        polls.get() >= 5
    };
    let err = tools.invoke(&replacement, &cancelled).unwrap_err();
    assert_eq!(artifact_tools::error_code(&err), "cancelled");
    assert_eq!(fs::read(&path)?, b"original");
    assert_eq!(fs::read_dir(path.parent().unwrap())?.count(), 1);
    tools.invoke(&replacement, &|| false)?;
    assert_eq!(fs::read(&path)?, payload);
    Ok(())
}

#[test]
fn receipt_write_failure_does_not_reclassify_a_verified_export() -> Result<()> {
    let data = Fixture::new()?;
    let tools = data.tools("chat")?;
    let reference = data.store.put_text("primary", "note", "chat")?;
    let db = Connection::open(data.dir.path().join("cas/artifact-grants.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_receipt BEFORE INSERT ON artifact_semantic_grant
         WHEN NEW.kind='artifact_export_receipt'
         BEGIN SELECT RAISE(ABORT,'receipt storage unavailable'); END;",
    )?;
    let save = json!({"operation":"save","ref":reference,"path":"saved.txt"});
    let result = tools.invoke(&save, &|| false)?;
    assert_eq!(result["verified"], true);
    assert!(result.get("receipt_ref").is_none());
    assert!(result["receipt_error"]
        .as_str()
        .unwrap()
        .contains("receipt storage unavailable"));
    assert_eq!(
        fs::read_to_string(data.dir.path().join("saved.txt"))?,
        "primary"
    );
    Ok(())
}

#[test]
fn versions_pin_full_work_scope_and_commit_only_with_events() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let scope = json!({"workspace_id":"w","branch_id":"b","workspace_revision":3,"attempt":2});
    let tools = data.tools("chat")?.with_work(&scope, work.clone())?;
    let create = json!({"operation":"create","title":"Notes","specification":{"title":"one"},
        "idempotency_key":"fixed","alias":"latest"});
    let first = tools.invoke(&create, &|| false)?;
    assert_eq!(first, tools.invoke(&create, &|| false)?);
    let id = &first["$variant1_handle"]["id"];
    assert_eq!(first["$variant1_handle"]["revision"], 2);
    assert_eq!(
        tools.invoke(&json!({"operation":"get","artifact_id":id}), &|| false)?,
        first
    );
    for key in ["workspace_id", "workspace_revision", "branch_id", "attempt"] {
        let mut incomplete = scope.clone();
        incomplete.as_object_mut().unwrap().remove(key);
        let hidden = data.tools("chat")?.with_work(&incomplete, work.clone())?;
        assert_eq!(
            hidden.invoke(&json!({"operation":"list"}), &|| false)?,
            json!([])
        );
        assert!(hidden
            .dispatch(&call(&first, "refresh", json!({})), &|| false)
            .is_err());
    }
    let mut conflict = create.clone();
    conflict["specification"]["title"] = "different".into();
    assert!(tools.invoke(&conflict, &|| false).is_err());
    let revise = call(&first, "revise", json!({"specification":{"title":"two"}}));
    db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_event BEFORE INSERT ON work_event
       BEGIN SELECT RAISE(ABORT,'writer failure'); END;",
    )?;
    assert!(tools.dispatch(&revise, &|| false).is_err());
    db.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_event;")?;
    let history = tools.dispatch(&call(&first, "history", json!({})), &|| false)?;
    assert_eq!(history.as_array().unwrap().len(), 1);
    let second = tools.dispatch(&revise, &|| false)?;
    let old = call(&first, "inspect", json!({}));
    assert!(tools
        .dispatch(&old, &|| false)
        .unwrap_err()
        .to_string()
        .contains("stale"));
    assert_eq!(
        tools.dispatch(&call(&first, "refresh", json!({})), &|| false)?,
        second
    );
    let alias = call(&second, "set_alias", json!({"alias":"latest"}));
    assert!(tools.dispatch(&alias, &|| false).is_err());
    let alias = call(
        &second,
        "set_alias",
        json!({"alias":"latest","expected_alias_version":1}),
    );
    let changed = tools.dispatch(&alias, &|| false)?;
    assert_eq!(changed["version"], 2);
    assert_eq!(changed["revision"], 2);
    assert_eq!(changed["event_cursor"], 4);
    let latest = tools.dispatch(&call(&first, "refresh", json!({})), &|| false)?;
    let inspect = call(&latest, "inspect", json!({"revision":1}));
    let snapshot = tools.dispatch(&inspect, &|| false)?;
    assert_eq!(snapshot["revision"]["revision"], 1);
    assert_eq!(snapshot["artifact"]["current_revision"], 2);
    assert_eq!(snapshot["aliases"][0]["revision"], 2);
    assert!(db
        .lock()
        .unwrap()
        .execute("DELETE FROM work_artifact_revision", [])
        .is_err());
    drop(tools);
    drop(work);
    drop(db);
    let (_db, work) = work_db(data.dir.path())?;
    let reopened = data.tools("chat")?.with_work(&scope, work)?;
    assert_eq!(reopened.dispatch(&inspect, &|| false)?, snapshot);
    Ok(())
}

#[test]
fn exact_alias_read_and_revision_links_obey_scope_fences_and_retain_history() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let scope = json!({"branch_id":"branch","workspace_id":"workspace","workspace_revision":3});
    let tools = data.tools("chat")?.with_work(&scope, work.clone())?;
    let original = json!({"title":"पहिलो", "rows":[[false,0,null]]});
    let first = tools.invoke(
        &json!({"operation":"create","alias":"latest","title":"A","specification":original}),
        &|| false,
    )?;
    let id = first["$variant1_handle"]["id"].as_str().unwrap();
    let second = tools.dispatch(
        &call(
            &first,
            "revise",
            json!({"specification":{"title":"second"}}),
        ),
        &|| false,
    )?;
    assert_eq!(second["$variant1_handle"]["revision"], 3);
    let pinned = tools.resolve_alias("latest")?;
    assert_eq!(pinned["artifact"]["current_revision"], 2);
    assert_eq!(pinned["revision"]["revision"], 1);
    assert_eq!(tools.get_specification(id, Some(1))?, original);
    assert_eq!(
        tools.get_specification(id, None)?,
        json!({"title":"second"})
    );
    for revision in [0, -1, 3] {
        assert!(tools.get_specification(id, Some(revision)).is_err());
    }
    for (chat, other) in [
        ("other", scope.clone()),
        (
            "chat",
            json!({"branch_id":"wrong","workspace_id":"workspace","workspace_revision":3}),
        ),
        (
            "chat",
            json!({"branch_id":"branch","workspace_id":"workspace","workspace_revision":4}),
        ),
    ] {
        let hidden = data.tools(chat)?.with_work(&other, work.clone())?;
        assert!(hidden.get_specification(id, None).is_err());
        assert!(hidden.resolve_alias("latest").is_err());
        assert!(hidden.link(id, 3, None, "job", "one", "source").is_err());
        assert!(hidden.tombstone(id, 3).is_err());
    }
    let mut narrower = scope.clone();
    narrower["attempt"] = 2.into();
    let child = data.tools("chat")?.with_work(&narrower, work.clone())?;
    assert_eq!(child.get_specification(id, Some(1))?, original);
    assert!(child.resolve_alias("latest").is_err());
    for method in ["tombstone", "link", "resolve_alias", "get_specification"] {
        assert!(tools
            .dispatch(&call(&second, method, json!({})), &|| false)
            .is_err());
    }
    assert!(tools.link(id, 2, Some(1), "job", "one", "source").is_err());
    assert!(tools.link(id, 3, Some(9), "job", "one", "source").is_err());
    assert!(tools.link(id, 3, None, "job", "one", " ").is_err());
    db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_change BEFORE INSERT ON work_event
         BEGIN SELECT RAISE(ABORT,'failed to append event'); END;",
    )?;
    assert!(tools.link(id, 3, None, "job", "one", "source").is_err());
    assert!(tools.tombstone(id, 3).is_err());
    assert_eq!(tools.resolve_alias("latest")?, pinned);
    assert!(
        tools.dispatch(&call(&second, "inspect", json!({})), &|| false)?["links"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    db.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_change;")?;
    let link = tools.link(id, 3, Some(1), "job", "one", "source")?;
    assert_eq!(link["event_cursor"], 4);
    assert_eq!(link["revision"], 1);
    let linked = tools.resolve_alias("latest")?;
    assert_eq!(linked["links"][0]["link_id"], link["link_id"]);
    assert_eq!(linked["links"][0]["artifact_revision"], 1);
    assert_eq!(linked["artifact"]["version"], 4);
    assert!(tools.tombstone(id, 3).is_err());
    let dead = tools.tombstone(id, 4)?;
    assert_eq!(dead["version"], 5);
    assert_eq!(dead["event_cursor"], 5);
    assert!(dead["tombstoned_at"].is_number());
    assert_eq!(tools.tombstone(id, 5)?["event_cursor"], 0);
    assert!(tools.resolve_alias("latest").is_err());
    assert_eq!(
        tools.invoke(&json!({"operation":"list"}), &|| false)?,
        json!([])
    );
    assert_eq!(tools.get_specification(id, Some(1))?, original);
    assert!(tools.link(id, 5, None, "job", "two", "output").is_err());
    let refreshed = tools.dispatch(&call(&second, "refresh", json!({})), &|| false)?;
    assert_eq!(
        refreshed["$variant1_handle"]["metadata"]["tombstoned"],
        true
    );
    assert_eq!(
        tools
            .dispatch(&call(&refreshed, "history", json!({})), &|| false)?
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(tools
        .dispatch(
            &call(&refreshed, "set_alias", json!({"alias":"other"})),
            &|| false
        )
        .is_err());
    assert!(tools
        .dispatch(
            &call(&refreshed, "revise", json!({"specification":original})),
            &|| false
        )
        .is_err());
    let events: i64 = db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM work_event", [], |r| r.get(0))?;
    assert_eq!(events, 5);
    Ok(())
}

#[test]
fn immutable_source_rejects_another_revisions_manifest_and_wrong_semantic_role() -> Result<()> {
    let data = Fixture::new()?;
    let (_db, work) = work_db(data.dir.path())?;
    let tools = data.tools("chat")?.with_work(&json!({}), work)?;
    let first = tools.invoke(
        &json!({"operation":"create","title":"Notes","specification":{"title":"first"}}),
        &|| false,
    )?;
    let id = first["$variant1_handle"]["id"].as_str().unwrap();
    let second = tools.dispatch(
        &call(
            &first,
            "revise",
            json!({"specification":{"title":"second"}}),
        ),
        &|| false,
    )?;
    let history = tools.dispatch(&call(&second, "history", json!({})), &|| false)?;
    let latest = history[0].clone();
    let returned = latest.clone();
    let callback: ArtifactWork =
        Arc::new(move |_| Ok(json!({"scope":{"chat_id":"chat"},"revision":returned})));
    let wrong_chat = data
        .tools("other")?
        .with_work(&json!({}), callback.clone())?;
    assert!(wrong_chat.get_specification(id, None).is_err());
    let wrong_revision = data.tools("chat")?.with_work(&json!({}), callback)?;
    assert!(wrong_revision.get_specification(id, Some(1)).is_err());
    let substituted = data.store.put_bytes(
        br#"{"title":"other"}"#,
        "application/vnd.variant1.artifact-spec+json",
        "other",
        "chat",
    )?;
    let mut wrong_manifest = latest.clone();
    wrong_manifest["manifest_ref"] = history[1]["manifest_ref"].clone();
    let mut wrong_role = latest;
    wrong_role["source_ref"] = substituted.clone().into();
    wrong_role["content_ref"] = substituted.into();
    wrong_role["manifest_ref"] = Value::Null;
    for row in [wrong_manifest, wrong_role] {
        let altered = data.tools("chat")?.with_work(
            &json!({}),
            Arc::new(move |_| Ok(json!({"scope":{"chat_id":"chat"},"revision":row}))),
        )?;
        assert!(altered.get_specification(id, None).is_err());
    }
    Ok(())
}

#[test]
fn source_images_are_frozen_and_verified_render_exports_remain_scoped() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let tools = data.tools("chat")?.with_work(&json!({}), work)?;
    let image = data.dir.path().join("preview.png");
    let args = json!({"operation":"create","title":"Example","specification":{
        "blocks":[{"type":"image","path":"preview.png"}]}});
    fs::write(&image, b"invalid")?;
    assert!(tools.invoke(&args, &|| false).is_err());
    fs::write(&image, STANDARD.decode(PNG)?)?;
    let artifact = tools.invoke(&args, &|| false)?;
    fs::remove_file(image)?;
    let receipt = tools.dispatch(&call(&artifact, "inspect", json!({})), &|| false)?;
    let reference = receipt["revision"]["source_ref"].as_str().unwrap();
    let source: Value = serde_json::from_slice(&data.store.read_bytes_scoped(reference, "chat")?)?;
    assert_eq!(source["blocks"][0]["data_base64"], PNG);
    assert_eq!(source["blocks"][0]["mime_type"], "image/png");
    assert!(source["blocks"][0].get("path").is_none());
    assert_eq!(
        tools.get_specification(receipt["artifact"]["artifact_id"].as_str().unwrap(), None)?,
        source
    );
    let rendered = data
        .store
        .put_text("rendered", "artifact_render", "other")?;
    db.lock().unwrap().execute("INSERT INTO work_artifact_render
        (render_id,artifact_id,artifact_revision,format,renderer,renderer_version,output_ref,status,created_at)
        VALUES ('render',?1,1,'md','test','1',?2,'succeeded',1.0)",
        params![receipt["artifact"]["artifact_id"].as_str(),rendered])?;
    let export = call(
        &artifact,
        "export",
        json!({"destination":"report.md","format":"markdown"}),
    );
    let dest = data.dir.path().join("report.md");
    assert!(tools.dispatch(&export, &|| false).is_err());
    assert!(!dest.exists());
    data.store.grant(&rendered, "chat", Some("other"))?;
    let result = tools.dispatch(&export, &|| false)?;
    assert_eq!(result["render_id"], "render");
    assert_eq!(result["verified"], true);
    assert_eq!(fs::read_to_string(dest)?, "rendered");
    Ok(())
}

#[tokio::test]
async fn cpython_reads_file_overflow_and_exports_bound_image_and_receipt() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let python = app.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    });
    if !python.is_file() {
        eprintln!(
            "Skipping artifact worker integration because {} is absent",
            python.display()
        );
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let manager = KernelManager::open(KernelConfig::source(app, dir.path(), "artifact-tools")?)?;
    let generation = manager.generation("chat")?;
    let store = manager.artifacts()?;
    let image = STANDARD.decode(PNG)?;
    store.put_bytes(&image, "image/png", "screenshot", "chat")?;
    fs::write(dir.path().join("file.txt"), "sample\n".repeat(155_000))?;
    let (_db, work) = work_db(dir.path())?;
    let mut registry = ToolRegistry::default();
    registry.artifact_work(work);
    let tools = ToolRuntime::with_registry(dir.path(), "artifact-tools", &manager, registry)?;
    let code = r#"
import hashlib, json
read = tools.read_file("file.txt")
assert read.artifact_ref and read.text is None
assert artifacts.read_bytes(read.artifact_ref) == b"sample\n" * 155000
summary = artifacts.read_text(read.artifact_ref, max_chars=6)
assert summary["text"] == "sample" and summary["truncated"]
screenshot, = artifacts.blobs(kind="screenshot")
assert screenshot.media_type == "image/png"
payload = await screenshot.read_bytes.async_()
assert payload.startswith(b"\x89PNG") and len(payload) == screenshot.size
saved = screenshot.save("image.png")
assert saved.verified and saved.sha256 == hashlib.sha256(payload).hexdigest()
assert json.loads(saved.receipt.read_bytes())["bytes"] == len(payload)
assert (await saved.receipt.save.async_("image.json")).verified
doc = artifacts.create("Notes", {"title":"start"}, metadata={"literal":{"$variant1_bytes":"unencoded"}})
assert artifacts.list()[0].id == doc.id == artifacts.get(doc.id).id
assert doc.inspect()["revision"]["metadata"]["literal"] == {"$variant1_bytes":"unencoded"}
updated = doc.revise(specification={"title":"end"})
assert doc.refresh().revision == updated.revision
assert [r["revision"] for r in updated.history()] == [2, 1]
"#;
    let mut request = CellRequest {
        chat_id: "chat".into(),
        generation,
        run_id: "run".into(),
        outer_tool_call_id: "outer".into(),
        execution_id: "artifact-test".into(),
        cwd: dir.path().to_owned(),
        namespace: json!({}),
        code: code.into(),
        timeout: Some(Duration::from_secs(20)),
    };
    let handler = tools.prepare(&mut request, "build")?;
    let (_cancel, rx) = watch::channel(false);
    let (progress, _events) = mpsc::channel(64);
    let result = timeout(
        Duration::from_secs(45),
        manager.execute(request, handler, rx, progress),
    )
    .await??;
    manager.shutdown().await?;
    tools.shutdown()?;
    assert_eq!(result.status, "ok", "{}", result.to_dict());
    assert_eq!(fs::read(dir.path().join("image.png"))?, image);
    let receipt: Value = serde_json::from_slice(&fs::read(dir.path().join("image.json"))?)?;
    assert_eq!(receipt["verified"], true);
    Ok(())
}

fn publish_fixture(
    data: &Fixture,
    work: ArtifactWork,
    spec: &Value,
    formats: &Value,
) -> Result<(ArtifactTools, Value, Value)> {
    let capture = Arc::new(Mutex::new(Value::Null));
    let saved = capture.clone();
    let tools = data
        .tools("chat")?
        .with_work(&json!({"workspace_id":"one","workspace_revision":7}), work)?
        .with_jobs(Arc::new(move |request| {
            let job = json!({"kind":request["kind"],"job_id":"job1","revision":2,"status":"running",
            "owner":{"kind":request["owner_kind"],"id":request["owner_id"]},
            "scope":request["scope"],"artifact_refs":request["artifact_refs"],
            "input_manifest":request["input_manifest"]});
            *saved.lock().unwrap() = job.clone();
            Ok(job)
        }));
    let doc = tools.invoke(
        &json!({"operation":"create","title":"Test","specification":spec}),
        &|| false,
    )?;
    let submit = call(
        &doc,
        "publish",
        json!({"formats":formats,"alias":"tested","idempotency_key":"test"}),
    );
    let handle = tools.dispatch(&submit, &|| false)?;
    assert_eq!(handle["$variant1_handle"]["id"], "job1");
    assert_eq!(handle["$variant1_handle"]["service"], "work");
    let job = capture.lock().unwrap().clone();
    Ok((tools, doc, job))
}

fn finish_publication(
    db: &Mutex<Connection>,
    store: &ArtifactStore,
    job: &Value,
    evidence: &Value,
) -> Result<Value> {
    let mut db = db.lock().unwrap();
    let tx = db.transaction()?;
    let result =
        publication::complete(&tx, store, job, evidence, &|event| append_work(&tx, event))?;
    tx.commit()?;
    Ok(result)
}

fn read_json(store: &ArtifactStore, reference: &Value) -> Result<Value> {
    Ok(serde_json::from_slice(
        &store.read_bytes_scoped(reference.as_str().unwrap(), "chat")?,
    )?)
}

#[test]
fn publication_cancellation_and_stale_evidence_cannot_replace_a_version() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let spec = json!({"title":"Title","blocks":[{"type":"paragraph","text":"Καλημέρα & 世界"}]});
    let (tools, doc, job) =
        publish_fixture(&data, work, &spec, &json!(["markdown", ".md", "html"]))?;
    let store = &data.store;
    let count = Cell::new(0);
    assert!(publication::render(store, &job, &|| count.get() > 0, &|_| {
        count.set(count.get() + 1);
        Ok(())
    })
    .is_err());
    assert_eq!(count.get(), 1);
    let mut other = job.clone();
    other["scope"]["chat_id"] = "other".into();
    assert!(publication::render(store, &other, &|| false, &|_| Ok(())).is_err());
    let evidence = publication::render(store, &job, &|| false, &|_| Ok(()))?;
    let mut changed = job.clone();
    changed["input_manifest"]["alias"] = "other".into();
    assert!(finish_publication(&db, store, &changed, &evidence).is_err());
    changed = job.clone();
    changed["cancel_requested"] = true.into();
    assert!(finish_publication(&db, store, &changed, &evidence).is_err());
    let mut tampered = read_json(store, &evidence["evidence_ref"])?;
    tampered["renders"][0]["validation"]["status"] = "failed".into();
    let forged =
        json!({"evidence_ref":store.put_json(&tampered,"artifact_render_evidence","chat")?});
    assert!(finish_publication(&db, store, &job, &forged).is_err());
    db.lock().unwrap().execute_batch(
        "CREATE TRIGGER abort_publish BEFORE INSERT ON work_event WHEN NEW.event_type='artifact.alias_set'
         BEGIN SELECT RAISE(ABORT,'simulated writer failure'); END;")?;
    assert!(finish_publication(&db, store, &job, &evidence).is_err());
    db.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER abort_publish;")?;
    let snapshot = tools.dispatch(&call(&doc, "inspect", json!({})), &|| false)?;
    assert_eq!(snapshot["renders"], json!([]));
    assert_eq!(snapshot["validations"], json!([]));
    assert_eq!(snapshot["aliases"], json!([]));
    let result = finish_publication(&db, store, &job, &evidence)?;
    assert_eq!(result["status"], "succeeded");
    let manifest = read_json(store, &result["result_ref"])?;
    assert_eq!(manifest["renders"].as_array().unwrap().len(), 2);
    assert_eq!(manifest["alias"]["alias"], "tested");
    assert_eq!(manifest["artifact_version"], 6);
    assert!(finish_publication(&db, store, &job, &evidence).is_err());
    let current = tools.dispatch(&call(&doc, "refresh", json!({})), &|| false)?;
    let export = call(
        &current,
        "export",
        json!({"destination":"verified.md","format":"md"}),
    );
    assert!(tools.dispatch(&export, &|| false)?["verified"] == true);
    assert_eq!(
        fs::read_to_string(data.dir.path().join("verified.md"))?,
        "# Title\n\nΚαλημέρα & 世界\n"
    );
    Ok(())
}

#[test]
fn scheduler_receipts_pin_scope_and_immutable_inputs() -> Result<()> {
    let data = Fixture::new()?;
    let (_db, work) = work_db(data.dir.path())?;
    let spec = json!({"title":"Test"});
    let (_tools, doc, job) = publish_fixture(&data, work.clone(), &spec, &json!(["md"]))?;
    let args = call(
        &doc,
        "publish",
        json!({"formats":["md"],"alias":"tested","idempotency_key":"test"}),
    );
    for (key, value) in [
        ("/owner/kind", json!("chat")),
        ("/scope/workspace_revision", json!(8)),
        ("/artifact_refs/0", json!("other")),
        ("/input_manifest/revision", json!(2)),
    ] {
        let mut altered = job.clone();
        *altered.pointer_mut(key).unwrap() = value;
        let tools = data
            .tools("chat")?
            .with_work(&job["scope"], work.clone())?
            .with_jobs(Arc::new(move |_| Ok(altered.clone())));
        assert!(tools
            .dispatch(&args, &|| false)
            .unwrap_err()
            .to_string()
            .contains("publication job identity mismatch"));
    }
    Ok(())
}

#[test]
fn publication_exports_last_requested_format_and_binds_reports() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let spec = json!({"title":"Title","rows":[["name","count"],["alpha",1]]});
    let formats = json!(["html", "csv", "md", "json"]);
    let (tools, doc, job) = publish_fixture(&data, work, &spec, &formats)?;
    let store = &data.store;
    let evidence = publication::render(store, &job, &|| false, &|_| Ok(()))?;
    let mut forged = read_json(store, &evidence["evidence_ref"])?;
    forged["renders"][1]["validation"]["report_ref"] =
        forged["renders"][0]["validation"]["report_ref"].clone();
    let altered =
        json!({"evidence_ref":store.put_json(&forged,"artifact_render_evidence","chat")?});
    assert!(finish_publication(&db, store, &job, &altered).is_err());
    assert!(tools.resolve_alias("tested").is_err());
    let result = finish_publication(&db, store, &job, &evidence)?;
    assert_eq!(result["status"], "succeeded");
    let snapshot = tools.resolve_alias("tested")?;
    for (i, fmt) in formats.as_array().unwrap().iter().enumerate() {
        let render = &snapshot["renders"][i];
        let row = &snapshot["validations"][i];
        let report = read_json(store, &row["report_ref"])?;
        assert_eq!(render["format"], *fmt);
        assert_eq!(row["schema"], "variant1.artifact-validation.v1");
        assert_eq!(row["render_id"], render["render_id"]);
        assert_eq!(
            row["validator"],
            format!("structural:{}", fmt.as_str().unwrap())
        );
        assert_eq!(report["schema"], "variant1.artifact-validation-report.v1");
        assert_eq!(report["format"], *fmt);
        for field in ["render_id", "validator", "status", "findings"] {
            assert_eq!(report[field], row[field]);
        }
    }
    let current = tools.dispatch(&call(&doc, "refresh", json!({})), &|| false)?;
    let exported = tools.dispatch(
        &call(&current, "export", json!({"destination":"default.json"})),
        &|| false,
    )?;
    assert_eq!(exported["render_id"], snapshot["renders"][3]["render_id"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(data.dir.path().join("default.json"))?)?,
        spec
    );
    for (id, fmt) in [("z-first", "md"), ("a-last", "json")] {
        let db = db.lock().unwrap();
        db.execute("INSERT INTO work_artifact_render
                (render_id,artifact_id,artifact_revision,format,renderer,renderer_version,output_ref,status,created_at)
                SELECT ?1,artifact_id,artifact_revision,format,renderer,renderer_version,output_ref,status,1.0
                FROM work_artifact_render WHERE format=?2",params![id,fmt])?;
        db.execute("INSERT INTO work_artifact_validation
                (validation_id,artifact_id,artifact_revision,validator,validator_version,status,created_at,render_id)
                SELECT ?1,artifact_id,artifact_revision,validator,validator_version,status,1.0,?1
                FROM work_artifact_validation WHERE validator=?2",params![id,format!("structural:{fmt}")])?;
    }
    let legacy = tools.resolve_alias("tested")?;
    assert_eq!(legacy["renders"][1]["render_id"], "a-last");
    assert_eq!(legacy["validations"][1]["render_id"], "a-last");
    Ok(())
}

#[test]
fn tombstone_blocks_staged_publication_and_new_jobs() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let (tools, doc, job) =
        publish_fixture(&data, work, &json!({"title":"Title"}), &json!(["md"]))?;
    let evidence = publication::render(&data.store, &job, &|| false, &|_| Ok(()))?;
    let id = doc["$variant1_handle"]["id"].as_str().unwrap();
    tools.tombstone(id, 1)?;
    assert!(finish_publication(&db, &data.store, &job, &evidence).is_err());
    let current = tools.dispatch(&call(&doc, "refresh", json!({})), &|| false)?;
    assert!(tools
        .dispatch(
            &call(&current, "publish", json!({"formats":["md"]})),
            &|| false
        )
        .is_err());
    let snapshot = tools.dispatch(&call(&current, "inspect", json!({})), &|| false)?;
    assert_eq!(snapshot["renders"], json!([]));
    assert_eq!(snapshot["validations"], json!([]));
    assert_eq!(snapshot["aliases"], json!([]));
    assert_eq!(snapshot["artifact"]["version"], 2);
    Ok(())
}

#[test]
fn publication_failed_validation_records_findings_and_withholds_alias() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let (_, _, job) = publish_fixture(
        &data,
        work,
        &json!({"blocks":[{"text":"{{cite:unresolved}}"}]}),
        &json!(["md"]),
    )?;
    let evidence = publication::render(&data.store, &job, &|| false, &|_| Ok(()))?;
    let result = finish_publication(&db, &data.store, &job, &evidence)?;
    assert_eq!(result["status"], "failed");
    let manifest = read_json(&data.store, &result["result_ref"])?;
    assert_eq!(manifest["valid"], false);
    assert!(manifest["alias"].is_null());
    assert_eq!(
        manifest["validations"][0]["findings"][0]["location"]["citation"],
        "unresolved"
    );
    Ok(())
}

fn python_artifacts(dir: &Path, script: &str) -> Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let child = std::process::Command::new(python)
        .args(["-I", "-B", "-c", script])
        .arg(backend)
        .current_dir(dir)
        .env("VARIANT1_DATA_DIR", dir)
        .output()?;
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    Ok(())
}

fn compare_with_python(data: &Fixture, spec: &Value, manifest: &Value) -> Result<()> {
    let dir = data.dir.path();
    let renders = &manifest["renders"];
    let reports = manifest["validations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| read_json(&data.store, &row["report_ref"]))
        .collect::<Result<Vec<_>>>()?;
    fs::write(dir.join("reports.json"), serde_json::to_vec(&reports)?)?;
    fs::write(dir.join("source.json"), serde_json::to_vec(spec)?)?;
    fs::write(dir.join("renders.json"), serde_json::to_vec(renders)?)?;
    for render in renders.as_array().unwrap() {
        let payload = data
            .store
            .read_bytes_scoped(render["output_ref"].as_str().unwrap(), "chat")?;
        fs::write(
            dir.join(format!("result.{}", render["format"].as_str().unwrap())),
            payload,
        )?;
    }
    python_artifacts(
        dir,
        r#"
import sys,json
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from artifacts.builders import build_artifact,normalized_sha256
from artifacts.validation import validate_payload
source=json.loads(Path('source.json').read_bytes())
for render,report in zip(json.loads(Path('renders.json').read_bytes()),json.loads(Path('reports.json').read_bytes()),strict=True):
    fmt=render['format']
    payload=Path('result.' + fmt).read_bytes()
    if fmt in ('md','html','json','csv','tsv','latex'):
        expected=build_artifact(source,fmt).payload
        assert payload==expected,(fmt,payload[:1200],expected[:1200])
    assert normalized_sha256(fmt,payload)==render['normalized_sha256'],fmt
    status,findings,metrics=validate_payload(fmt,payload,specification=source)
    assert status in ('passed','warning'),(fmt,status,findings,metrics)
    assert report['status']==status,(fmt,report,findings)
    assert report['validator']=='structural:'+fmt
    assert report['format']==fmt
    assert report['schema']=='variant1.artifact-validation-report.v1'
    assert report['metrics']==metrics,(fmt,report['metrics'],metrics)
    if fmt=='pdf':
        from pypdf import PdfReader
        pages=PdfReader('result.pdf').pages
        assert metrics['missing_text_characters']==0
        assert 'Hello 中文' in ' '.join(pages[0].extract_text().split())
        assert len(pages)==2 and any(page.images for page in pages)
"#,
    )
}

#[test]
#[ignore = "requires backend virtual environment and artifact libraries"]
fn python_and_rust_share_revisions_scope_grants_and_aliases() -> Result<()> {
    let data = Fixture::new()?;
    let dir = data.dir.path();
    let access = |script: &str| {
        python_artifacts(
            dir,
            &format!(
                r#"
import sys
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from artifacts import ContentAddressedArtifactStore, create_artifact_runtime
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService
work=WorkService.open(str(Path('work.sqlite3').resolve()))
store=ContentAddressedArtifactStore(str(Path('cas').resolve()))
api=create_artifact_runtime(work, store)
scope=WorkScope(chat_id='chat',workspace_id='w',workspace_revision=2,branch_id='b')
{script}
"#
            ),
        )
    };
    access(
        r#"
api.create(title='Source',kind='report',scope=scope,alias='prior',idempotency_key='stable',
           specification={'title':'पहिलो','rows':[[False,0,None]]},producer={'source':'python'})
"#,
    )?;
    let scope = json!({"workspace_id":"w","workspace_revision":2,"branch_id":"b"});
    {
        let (_db, work) = work_db(dir)?;
        let tools = data.tools("chat")?.with_work(&scope, work)?;
        let first = tools.resolve_alias("prior")?;
        let id = first["artifact"]["artifact_id"].as_str().unwrap();
        assert_eq!(
            tools.get_specification(id, Some(1))?,
            json!({"title":"पहिलो","rows":[[false,0,null]]})
        );
        let doc = tools.invoke(&json!({"operation":"get","artifact_id":id}), &|| false)?;
        let second = tools.dispatch(
            &call(&doc, "revise", json!({"specification":{"title":"第二"}})),
            &|| false,
        )?;
        tools.dispatch(
            &call(&second, "set_alias", json!({"alias":"revised"})),
            &|| false,
        )?;
        tools.link(id, 4, Some(2), "job", "build", "output")?;
    }
    access(
        r#"
old=api.resolve_alias('prior',scope=scope)
new=api.resolve_alias('revised',scope=scope)
assert old.revision.revision==1 and new.revision.revision==2
assert new.artifact.artifact_id==old.artifact.artifact_id
assert new.artifact.version==5 and new.links[0]['role']=='output'
assert api.get_specification(new.artifact.artifact_id)=={'title':'第二'}
api.tombstone(new.artifact.artifact_id,expected_version=5)
"#,
    )?;
    let (_db, work) = work_db(dir)?;
    let tools = data.tools("chat")?.with_work(&scope, work)?;
    assert!(tools.resolve_alias("prior").is_err());
    assert!(tools.resolve_alias("revised").is_err());
    Ok(())
}

#[test]
#[ignore = "requires backend virtual environment and artifact libraries"]
fn publication_text_builders_match_python_bytes() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let spec = json!({"title":"  A < B & 世界 \"'  ","blocks":[
        {"type":"heading","level":3,"text":" Ω and a_b~^ "},
        {"type":"paragraph","text":"Text 100% & \\ / # $ { } < >"},
        {"type":"code","language":"c++!","text":"print('hello')"},
        {"type":"bullets","items":[false,0,"first",null,"second"]},
        {"type":"table","rows":[["a","b"],[0,true],["single"]]},
        {"type":"quote","text":"one\ntwo"},{"type":"page_break"},{"text":"End"}],
        "rows":[[0,false,null,"a,b"],["\t","a\"b","line\nbreak"],[""]]});
    let (_, _, job) = publish_fixture(
        &data,
        work,
        &spec,
        &json!(["md", "html", "json", "csv", "tsv", "latex"]),
    )?;
    let evidence = publication::render(&data.store, &job, &|| false, &|_| Ok(()))?;
    let result = finish_publication(&db, &data.store, &job, &evidence)?;
    let manifest = read_json(&data.store, &result["result_ref"])?;
    compare_with_python(&data, &spec, &manifest)
}

#[test]
fn publication_pdf_uses_scoped_previews_and_refuses_lost_unicode() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let source = json!({"title":"Hello 中文","blocks":[
        {"type":"heading","text":"こんにちは 안녕하세요"},
        {"type":"paragraph","text":"再次检查 中文\nΑθήνα café"},
        {"type":"bullets","items":["one","two",false,0]},
        {"type":"page_break"},
        {"type":"table","rows":[["x","y"],[0,1]]},
        {"type":"image","data_base64":PNG,"width_in":0.5,"alt":"image"}]});
    let (_, _, job) = publish_fixture(&data, work.clone(), &source, &json!(["pdf"]))?;
    let evidence = publication::render(&data.store, &job, &|| false, &|_| Ok(()))?;
    assert_eq!(
        evidence,
        publication::render(&data.store, &job, &|| false, &|_| Ok(()))?
    );
    let result = finish_publication(&db, &data.store, &job, &evidence)?;
    let manifest = read_json(&data.store, &result["result_ref"])?;
    let render = &manifest["renders"][0];
    assert_eq!(manifest["valid"], true);
    let report = read_json(&data.store, &manifest["validations"][0]["report_ref"])?;
    let expected = "Hello中文こんにちは안녕하세요再次检查中文Αθήναcaféonetwoxy1image";
    assert_eq!(
        report["metrics"]["expected_text_characters"],
        expected.chars().count()
    );
    assert_eq!(report["metrics"]["missing_text_characters"], 0);
    assert_eq!(report["metrics"]["blank_pages"], 0);
    assert_eq!(report["metrics"]["pages"], 2);
    assert_eq!(report["output_ref"], render["output_ref"]);
    assert_eq!(report["source_ref"], job["artifact_refs"][0]);
    let pdf = data
        .store
        .read_bytes_scoped(render["output_ref"].as_str().unwrap(), "chat")?;
    assert!(pdf.starts_with(b"%PDF-"));
    assert!(pdf.len() < 1_000_000);
    let preview = render["preview_refs"][0].as_str().unwrap();
    assert!(data.store.read_bytes_scoped(preview, "unrelated").is_err());
    let png = data.store.read_bytes_scoped(preview, "chat")?;
    let decoded = image::load_from_memory(&png)?.into_rgb8();
    assert_eq!(decoded.dimensions(), (1200, 800));
    assert!(decoded.pixels().any(|v| v[0] < 40));
    let diagnostics = read_json(&data.store, &render["diagnostics_ref"])?;
    assert_eq!(diagnostics["findings"][0]["code"], "preview_is_spec_render");
    let (_, _, unavailable) = publish_fixture(&data, work, &json!({"title":"🜺"}), &json!(["pdf"]))?;
    assert!(
        publication::render(&data.store, &unavailable, &|| false, &|_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("supplementary")
    );
    Ok(())
}

#[test]
fn publication_pdf_rejects_old_reports_or_same_size_substitution_before_alias() -> Result<()> {
    let data = Fixture::new()?;
    let (db, work) = work_db(data.dir.path())?;
    let source = json!({"title":"Original","blocks":[{"text":"Keep every glyph."}]});
    let (tools, doc, job) = publish_fixture(&data, work, &source, &json!(["pdf"]))?;
    let store = &data.store;
    let evidence = publication::render(store, &job, &|| false, &|_| Ok(()))?;
    let staged = read_json(store, &evidence["evidence_ref"])?;
    let report = read_json(store, &staged["renders"][0]["validation"]["report_ref"])?;
    let reject = |changed: Value| -> Result<()> {
        let forged =
            json!({"evidence_ref":store.put_json(&changed,"artifact_render_evidence","chat")?});
        let error = finish_publication(&db, store, &job, &forged).unwrap_err();
        assert!(
            error.to_string().contains("PDF text verification"),
            "{error}"
        );
        let current = tools.dispatch(&call(&doc, "inspect", json!({})), &|| false)?;
        assert_eq!(current["aliases"], json!([]));
        assert_eq!(current["renders"], json!([]));
        Ok(())
    };
    for field in ["expected_text_characters", "missing_text_characters"] {
        let mut old = report.clone();
        old["metrics"].as_object_mut().unwrap().remove(field);
        let mut changed = staged.clone();
        changed["renders"][0]["validation"]["report_ref"] = store
            .put_json(&old, "artifact_validation_report", "chat")?
            .into();
        reject(changed)?;
    }
    let mut changed = staged;
    let mut bytes = store.read_bytes_scoped(report["output_ref"].as_str().unwrap(), "chat")?;
    let at = bytes.windows(10).position(|s| s == b"/ToUnicode").unwrap();
    bytes[at] = b'!';
    let output = store.put_bytes(&bytes, "application/pdf", "artifact_render_pdf", "chat")?;
    let digest = output.strip_prefix("artifact://sha256/").unwrap();
    changed["digests"]["pdf"] = digest.into();
    changed["renders"][0]["normalized_sha256"] = digest.into();
    changed["renders"][0]["output_ref"] = output.into();
    reject(changed)?;
    let completed = finish_publication(&db, store, &job, &evidence)?;
    assert_eq!(completed["status"], "succeeded");
    Ok(())
}

#[test]
#[ignore = "requires backend virtual environment and artifact readers"]
fn publication_binary_exports_open_in_python_readers() -> Result<()> {
    for (spec, formats) in [
        (
            json!({"title":"Hello 中文","blocks":[
            {"type":"heading","text":"こんにちは 안녕하세요"},
            {"type":"paragraph","text":"再次检查 中文\nΑθήνα café"},
            {"type":"bullets","items":["one","two",false,0]},
            {"type":"page_break"},
            {"type":"table","rows":[["x","y"],[0,1]]},
            {"type":"image","data_base64":PNG,"width_in":0.5,"alt":"image"}]}),
            json!(["pdf", "docx"]),
        ),
        (
            json!({"slides":[{"title":"Results","blocks":[{"text":"Olá 世界"}]},{"title":"Two","blocks":[{"text":"Second"}]}]}),
            json!(["pptx"]),
        ),
        (
            json!({"sheets":[{"name":"Stats","rows":[["Value","Name"],[42,"世界"],["=A2+1","Next"]]}]}),
            json!(["xlsx"]),
        ),
    ] {
        let data = Fixture::new()?;
        let (db, work) = work_db(data.dir.path())?;
        let (_, _, job) = publish_fixture(&data, work, &spec, &formats)?;
        let evidence = publication::render(&data.store, &job, &|| false, &|_| Ok(()))?;
        let result = finish_publication(&db, &data.store, &job, &evidence)?;
        let manifest = read_json(&data.store, &result["result_ref"])?;
        assert_eq!(manifest["valid"], true, "{manifest}");
        compare_with_python(&data, &spec, &manifest)?;
    }
    Ok(())
}
