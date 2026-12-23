use anyhow::{bail, ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use variant1_runtime::bridge::{Cancellation, InvokeHandler};
use variant1_runtime::catalog::{Catalog, Mount};
use variant1_runtime::kernel::{CellRequest, KernelConfig, KernelManager};

fn descriptors() -> Vec<Value> {
    vec![
        json!({"category_id":"operate","alias":"ask_user","params":{"question":{"type":"string","required":true}}}),
        json!({"category_id":"build","alias":"artifacts","methods":[
            {"name":"fetch","operation":"lookup","description":"Retrieve a stored artifact.","params":{"key":{"type":"string","required":true}}}
        ]}),
        json!({"category_id":"build","alias":"run_command","params":{"command":{"type":"string","required":true}}}),
        json!({"category_id":"explore","alias":"web_search","description":"Find online records.",
            "params":{"query":{"type":"string","required":true}}}),
        json!({"category_id":"build","alias":"read_file","params":{"path":{"type":"string","required":true}},
            "signature":"read_file(path)","description":"Read a file.","effect_class":"read"}),
        json!({"category_id":"base","alias":"session","methods":[{"alias":"context","signature":"context()"}]}),
    ]
}

fn invoke(descriptor: &Value, args: Value) -> Value {
    json!({
        "op":"invoke",
        "ref_id":descriptor["ref_id"],
        "catalog_release_id":descriptor["catalog_release_id"],
        "category_id":descriptor["category_id"],
        "slot_id":descriptor["slot_id"],
        "slot_version":descriptor["slot_version"],
        "mount_revision":descriptor["mount_revision"],
        "args":args,
    })
}

#[test]
fn only_official_slots_and_available_controls_are_exposed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Catalog::open(dir.path(), descriptors())?;
    let base = catalog.mount("chat", "", 3)?;
    let doc = &base.document;
    assert_eq!(doc["schema"], "variant1.astb.namespace.v1");
    assert_eq!(doc["profile"], "trusted-local.v1");
    assert_eq!(doc["session"]["kernel_generation"], 3);
    assert_eq!(doc["mount_revision"], 0);
    assert!(doc["selected_category_id"].is_null());
    assert_eq!(doc["capabilities"], json!([]));
    assert_eq!(doc["mounted_objects"], json!({}));
    assert_eq!(doc["retained_capability_ref_ids"], json!([]));
    assert_eq!(doc["category_options"][0]["seed_slots"], 3);
    assert_eq!(
        doc["category_options"][0]["vacant_slot_ids"],
        json!(["build/7", "build/8"])
    );
    assert!(!doc["catalog_index"].to_string().contains("ref_id"));
    assert!(!doc
        .to_string()
        .contains(base.dispatch["ref_id"].as_str().unwrap()));
    let api = &doc["python_apis"]["session"]["methods"];
    assert_eq!(api[0]["alias"], "status");
    assert_eq!(api[1]["alias"], "context");
    assert_eq!(
        base.resolve(&invoke(&api[0], json!({"operation":"status"})))?,
        "session"
    );
    assert!(base
        .resolve(&invoke(&api[0], json!({"operation":"reset"})))
        .is_err());
    assert_eq!(
        base.resolve(&invoke(&base.dispatch, json!({})))?,
        "remote_handle_dispatch"
    );
    assert!(catalog.mount("chat", "build", 0).is_err());
    for category in ["", "base", "other"] {
        assert!(catalog.select("chat", category).is_err());
    }
    let selection = catalog.select("chat", " BUILD ")?;
    assert_eq!(selection["mount_revision"], 1);
    assert_eq!(selection["unchanged"], false);
    assert!(selection["mount_card"]
        .as_str()
        .unwrap()
        .contains("artifacts.fetch(key)"));
    assert!(selection["mount_card"]
        .as_str()
        .unwrap()
        .contains("tools.read_file(path)"));
    assert_eq!(catalog.select("chat", "build")?["unchanged"], true);
    let current = catalog.mount("chat", "", 3)?;
    let tools = &current.document["capabilities"];
    assert_eq!(tools.as_array().unwrap().len(), 2);
    assert_eq!(tools[0]["alias"], "read_file");
    assert_eq!(tools[0]["position"], 1);
    assert_eq!(tools[1]["position"], 5);
    assert!(tools[1]["slot_id"].as_str().unwrap().ends_with("/build/5"));
    let artifacts = &current.document["mounted_objects"]["artifacts"];
    assert_eq!(artifacts["position"], 6);
    let fetch = &artifacts["methods"][0];
    assert_eq!(fetch["fixed_arguments"], json!({"operation":"lookup"}));
    assert_eq!(
        current.resolve(&invoke(fetch, json!({"operation":"lookup"})))?,
        "artifacts"
    );
    assert!(current
        .resolve(&invoke(fetch, json!({"operation":"fetch"})))
        .is_err());
    assert!(base.resolve(&invoke(&tools[0], json!({}))).is_err());
    Ok(())
}

#[test]
fn malformed_and_conflicting_bindings_fail_at_registration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for bad in [
        json!({"category_id":"build","alias":"ask_user"}),
        json!({"category_id":"build","alias":"remote_handle_dispatch"}),
        json!({"category_id":"build","alias":"artifacts","methods":[]}),
        json!({"category_id":"build","alias":"read_file","methods":[{"name":"extra"}]}),
        json!({"category_id":"build","alias":"read_file","params":{"class":{}}}),
        json!({"category_id":"base","alias":"session","methods":[{"name":"status"}]}),
        json!({"category_id":"base","alias":"toolbelt","methods":[{"name":"inspect"}]}),
        json!({"category_id":"explore","alias":"computer","methods":[{"name":"documentation"}]}),
    ] {
        assert!(
            Catalog::open(dir.path(), vec![bad.clone()]).is_err(),
            "{bad}"
        );
    }
    let mut duplicate = descriptors();
    duplicate.push(duplicate[0].clone());
    assert!(Catalog::open(dir.path(), duplicate).is_err());
    Ok(())
}

#[test]
fn retained_proxies_require_exact_grants_beyond_history_page() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Catalog::open(dir.path(), descriptors())?;
    let base = catalog.mount("chat", "", 8)?;
    let session = invoke(
        &base.document["python_apis"]["session"]["methods"][0],
        json!({"operation":"status"}),
    );
    let build = catalog.mount("chat", "build", 8)?;
    let old = invoke(&build.document["capabilities"][0], json!({"path":"file"}));
    let handle = invoke(&build.dispatch, json!({"method":"status"}));
    for i in 0..24 {
        catalog.select("chat", if i % 2 == 0 { "operate" } else { "explore" })?;
    }
    let current = catalog.mount("chat", "", 8)?;
    assert_eq!(
        current.document["mount_history"].as_array().unwrap().len(),
        20
    );
    assert_eq!(
        current.document["retained_category_ids"],
        json!(["build", "operate", "explore"])
    );
    assert_eq!(current.document["capabilities"][0]["alias"], "web_search");
    assert_eq!(current.document["mounted_objects"], json!({}));
    assert_eq!(current.resolve(&old)?, "read_file");
    assert_eq!(current.resolve(&session)?, "session");
    assert_eq!(current.resolve(&handle)?, "remote_handle_dispatch");
    for (key, value) in [
        ("ref_id", json!("guessed")),
        ("catalog_release_id", json!("prior")),
        ("slot_id", json!("build/1")),
        ("slot_version", json!(1)),
        ("slot_version", json!(false)),
        ("category_id", json!("explore")),
        ("mount_revision", json!(2)),
        ("mount_revision", json!(0)),
        ("mount_revision", json!(26)),
        ("mount_revision", json!("1")),
        ("generation", json!(7)),
        ("chat_id", json!("different")),
        ("args", json!([])),
    ] {
        let mut forged = old.clone();
        forged[key] = value;
        assert!(current.resolve(&forged).is_err(), "{forged}");
    }
    for elsewhere in [
        catalog.mount("other", "build", 8)?,
        catalog.mount("chat", "", 9)?,
    ] {
        for request in [&old, &session, &handle] {
            assert!(elsewhere.resolve(request).is_err());
        }
    }
    Ok(())
}

#[test]
fn selection_is_atomic_and_legacy_state_remains_untouched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let legacy = dir.path().join("astb.sqlite3");
    let db = Connection::open(&legacy)?;
    db.execute_batch(
        "CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY, lifecycle_state TEXT, action_surface TEXT, trust_profile TEXT, selected_category_id TEXT);
         INSERT INTO astb_chat_runtime VALUES ('chat','active','trusted-local.v1','trusted-local.v1','build'),
            ('deleted','deleted','trusted-local.v1','trusted-local.v1','operate'),
            ('incompatible','active','different','restricted','operate');"
    )?;
    drop(db);
    let original = std::fs::read(&legacy)?;
    let release = {
        let catalog = Catalog::open(dir.path(), descriptors())?;
        for id in ["deleted", "incompatible"] {
            assert!(catalog.mount(id, "", 1).is_err());
        }
        assert_eq!(catalog.peek("chat")?["rebase_required"], true);
        assert!(catalog.mount("chat", "", 1).is_err());
        catalog.structural_rebase("chat", "", 0)?;
        let mut previous = catalog.mount("chat", "build", 1)?;
        assert_eq!(previous.document["selected_category_id"], "build");
        let mut live = previous.clone();
        live.document["work_scope"] = json!({"chat_id":"chat", "workspace_id":"w"});
        live.document["workspace_root_ids"] = json!(["root"]);
        let change = live.toolbelt(&json!({"operation":"mount","category":"operate"}))?;
        assert_eq!(change["mount_revision"], 3);
        assert_eq!(change["mount_status"], "pending");
        assert_eq!(live.document["selected_category_id"], "operate");
        assert_eq!(live.document["workspace_root_ids"], json!(["root"]));
        assert_eq!(
            live.session(&json!({"operation":"status"}))?["work_scope"],
            live.document["work_scope"]
        );
        assert!(previous
            .toolbelt(&json!({"operation":"mount","category":"explore"}))
            .is_err());
        previous.document["catalog_release_id"].clone()
    };
    let mut reversed = descriptors();
    reversed.reverse();
    let restored = Catalog::open(dir.path(), reversed)?.mount("chat", "", 2)?;
    assert_eq!(restored.document["catalog_release_id"], release);
    assert_eq!(restored.document["selected_category_id"], "operate");
    assert_eq!(
        restored.document["retained_category_ids"],
        json!(["build", "operate"])
    );
    assert_eq!(restored.document["mount_revision"], 3);
    let mut updated = descriptors();
    updated[0]["handler_revision"] = "next".into();
    let upgraded = Catalog::open(dir.path(), updated)?.mount("chat", "", 3)?;
    assert_ne!(upgraded.document["catalog_release_id"], release);
    assert_eq!(
        upgraded.document["retained_category_ids"],
        json!(["operate"])
    );
    assert!(upgraded
        .resolve(&restored.document["capabilities"][0])
        .is_err());
    assert_eq!(std::fs::read(&legacy)?, original);
    Ok(())
}

#[test]
fn discovery_is_ranked_and_does_not_grant_an_unselected_category() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut mount = Catalog::open(dir.path(), descriptors())?.mount("chat", "operate", 2)?;
    let original = mount.document.clone();
    let results =
        mount.toolbelt(&json!({"operation":"search","query":"tools.read_file","width":1}))?;
    assert_eq!(results.as_array().unwrap().len(), 1);
    assert_eq!(results[0]["alias"], "read_file");
    assert_eq!(results[0]["select"], "ipython(category='build')");
    let result = mount.toolbelt(&json!({"operation":"search","query":"artifacts.fetch"}))?;
    assert_eq!(
        result[0]["matched_methods"][0]["call"],
        "artifacts.fetch(key)"
    );
    assert_eq!(result[0]["rank"], 1);
    assert!(!result.to_string().contains("ref_id"));
    assert_eq!(
        mount.toolbelt(&json!({"operation":"search","query":"the tools"}))?,
        json!([])
    );
    for bad in [
        json!({"operation":"search","query":"file","width":0}),
        json!({"operation":"search","query":"file","width":6}),
        json!({"operation":"mount","category":"explore","discard_previous":true}),
        json!({"operation":"mount","category":"base"}),
        json!({"operation":"reset_all"}),
    ] {
        assert!(mount.toolbelt(&bad).is_err());
    }
    assert_eq!(mount.document, original);
    Ok(())
}

fn route(mount: &mut Mount, request: &Value) -> Result<Value> {
    let args = &request["args"];
    let result = match mount.resolve(request)?.as_str() {
        "toolbelt" => {
            let result = mount.toolbelt(args)?;
            if args["operation"] == "mount" {
                return Ok(json!({"ok":true,"result":result,"namespace":mount.document}));
            }
            result
        }
        "session" => mount.session(args)?,
        "read_file" => args["path"].clone(),
        "web_search" => args["query"].clone(),
        "artifacts" => {
            ensure!(args["operation"] == "lookup" && args["key"] == "stored");
            json!({"$variant1_handle":{
                "service":"artifacts","kind":"blob","id":"stored","generation":1,
                "revision":1,"metadata":{},"_dispatch":mount.dispatch,
            }})
        }
        "remote_handle_dispatch" => {
            ensure!(args["handle"]["id"] == "stored" && args["method"] == "status");
            json!("ready")
        }
        alias => bail!("unexpected alias {alias}"),
    };
    Ok(json!({"ok":true,"result":result}))
}

#[tokio::test]
async fn real_worker_mounts_immediately_and_keeps_saved_handles() -> Result<()> {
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
            "Skipping worker catalog integration because {} is absent",
            python.display()
        );
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let manager = KernelManager::open(KernelConfig::source(app, dir.path(), "catalog-test")?)?;
    let generation = manager.generation("chat")?;
    let catalog = Catalog::open(&dir.path().join("data/astb"), descriptors())?;
    let code = r#"
assert toolbelt.inspect()["selected_category_id"] is None
assert session.status()["chat_id"] == "chat"
assert "read_file" not in tools.methods()
assert toolbelt.describe("build")["selected"] is False
assert toolbelt.search("tools.read_file")[0]["alias"] == "read_file"
assert toolbelt.mount("build")["installed"]
old = tools.read_file
assert old("before") == "before"
blob = artifacts.fetch("stored")
assert toolbelt.mount("explore")["installed"]
assert tools.web_search("after") == "after"
assert "read_file" not in tools.methods()
assert old("retained") == "retained"
assert blob.call("status") == "ready"
assert session.status()["selected_category_id"] == "explore"
assert [row["category_id"] for row in toolbelt.history()] == ["build","explore"]
"#;
    let mount = catalog.mount("chat", "", generation)?;
    let request = CellRequest {
        chat_id: "chat".into(),
        generation,
        run_id: "run".into(),
        outer_tool_call_id: "outer".into(),
        execution_id: "catalog-test".into(),
        cwd: dir.path().to_owned(),
        namespace: mount.document.clone(),
        code: code.into(),
        timeout: Some(Duration::from_secs(20)),
    };
    let state = Arc::new(Mutex::new(mount));
    let handler: Arc<dyn InvokeHandler> = Arc::new(move |request: Value, _: Cancellation| {
        let state = state.clone();
        async move { route(&mut state.lock().unwrap(), &request) }
    });
    let (_cancel, rx) = watch::channel(false);
    let (progress, _events) = mpsc::channel(64);
    let result = timeout(
        Duration::from_secs(45),
        manager.execute(request, handler, rx, progress),
    )
    .await??;
    manager.shutdown().await?;
    assert_eq!(result.status, "ok", "{}", result.to_dict());
    assert_eq!(
        catalog.mount("chat", "", generation)?.document["selected_category_id"],
        "explore"
    );
    Ok(())
}

#[test]
fn status_projection_preserves_admitted_identity_and_rejects_worker_override() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Catalog::open(dir.path(), descriptors())?;
    let mut mount = catalog.mount("caller", "build", 13)?;
    let args = json!({"operation":"status"});
    mount.document["work_scope"] = json!({"work_id":"admitted"});
    let host = json!({
        "chat_id":"other","work_scope":{},"kernel_generation":21,"mount_revision":498,
        "private":"host-only","kernel":{"state":"executing"},"budget_limits":{"tokens":400},
        "budget_used":{"tokens":23},"continuation_state":"running"
    });
    let status = mount.session_status(&args, &host)?;
    assert_eq!(status["chat_id"], "caller");
    assert_eq!(status["work_scope"], json!({"work_id":"admitted"}));
    assert_eq!(status["kernel_generation"], 13);
    assert_eq!(status["mount_revision"], mount.document["mount_revision"]);
    assert_eq!(status["selected_category_id"], "build");
    for key in [
        "kernel",
        "budget_limits",
        "budget_used",
        "continuation_state",
    ] {
        assert_eq!(status[key], host[key]);
    }
    assert!(status.get("private").is_none());
    assert_eq!(mount.session(&args)?["kernel"], json!({}));
    assert!(mount
        .session_status(&json!({"operation":"status","budget_used":{}}), &host)
        .is_err());
    assert!(mount
        .session_status(&args, &json!({"kernel":"running"}))
        .is_err());
    assert!(mount
        .session_status(&args, &json!({"continuation_state":""}))
        .is_err());
    Ok(())
}

#[test]
fn child_only_outcomes_are_bound_to_the_restricted_catalog_and_never_auto_follow() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let regular = Catalog::open(dir.path(), vec![])?;
    let restricted = Catalog::open(
        dir.path(),
        vec![json!({
            "category_id":"base","alias":"session","methods":[{"name":"report_outcome","params":{
                "status":{"type":"string","required":true},"summary":{"type":"string","required":true}
            }}]
        })],
    )?;
    let options = json!({"operation":"report_outcome","status":"completed","summary":"complete"});
    let normal = regular.mount("regular", "", 1)?;
    assert_eq!(normal.document["session"]["child_outcome_available"], false);
    assert!(normal
        .resolve(&invoke(
            &normal.document["python_apis"]["session"]["methods"][0],
            options.clone()
        ))
        .is_err());
    let child = restricted.mount("child", "", 1)?;
    assert_eq!(child.document["session"]["child_outcome_available"], true);
    let request = invoke(
        &child.document["python_apis"]["session"]["methods"][1],
        options,
    );
    assert_eq!(child.resolve(&request)?, "session");
    assert!(normal.resolve(&request).is_err());
    assert!(restricted.mount("regular", "", 1).is_err());
    assert!(regular.mount("child", "", 1).is_err());
    assert_eq!(regular.peek("child")?["rebase_required"], true);
    assert_eq!(
        restricted.peek("regular")?["child_outcome_available"],
        false
    );
    assert!(
        !regular.runtime_prompt_projection("regular", 1, "", false)?["turn"]
            .as_str()
            .unwrap()
            .contains("session.report_outcome")
    );
    assert!(
        restricted.runtime_prompt_projection("child", 1, "", false)?["turn"]
            .as_str()
            .unwrap()
            .contains("session.report_outcome")
    );
    Ok(())
}
