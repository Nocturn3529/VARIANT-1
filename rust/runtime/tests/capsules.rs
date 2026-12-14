use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command, sync::Mutex};
use tempfile::{tempdir, TempDir};
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::kernel::capsules::{worker_limits, CapsuleContext, CapsuleStore};

const WORKER: &str = "variant1.kernel-capsule-worker.v1";

struct Host {
    root: TempDir,
    cas: ArtifactStore,
    db: Mutex<Connection>,
}

impl Host {
    fn new() -> Result<Self> {
        let root = tempdir()?;
        let cas = ArtifactStore::open(root.path().join("cas"))?;
        let db = Connection::open(root.path().join("cells.sqlite3"))?;
        db.execute_batch("CREATE TABLE kernel_cell_ledger(sequence INTEGER PRIMARY KEY,execution_id TEXT,chat_id TEXT);
            INSERT INTO kernel_cell_ledger VALUES(2,'last-in-A','A'),(3,'other','B');")?;
        Ok(Self {
            root,
            cas,
            db: Mutex::new(db),
        })
    }

    fn store(&self) -> Result<CapsuleStore<'_>> {
        CapsuleStore::new(&self.cas, &self.db)
    }

    fn capture(&self) -> Result<Value> {
        let store = self.store()?;
        store.commit_capture(store.prepare_capture(&ctx("A"))?, &capture())
    }
}

fn ctx(chat: &str) -> CapsuleContext {
    CapsuleContext {
        chat_id: chat.to_owned(),
        generation: 1,
        profile_id: "core.v1".to_owned(),
        catalog_release_id: "catalog-1".to_owned(),
        workspace_digest: "workspace".to_owned(),
        environment_digest: "environment".to_owned(),
    }
}

fn registry() -> Value {
    let names = [
        ("bytes.v1", "application/octet-stream"),
        ("text.utf8.v1", "text/plain; charset=utf-8"),
        ("json.strict.v1", "application/json"),
    ];
    let serializers:Vec<_>=names.iter().map(|(id,media)|json!({"id":id,"portable":true,"available":true,"packages":{},"revision":1,"media_type":media})).collect();
    json!({"schema":"variant1.kernel-serializer-registry.v1","serializers":serializers})
}

fn entry(name: &str, serializer: &str, type_name: &str, data: &[u8]) -> Value {
    json!({"name":name,"serializer":serializer,"type":type_name,"sha256":format!("{:x}",Sha256::digest(data)),
        "bytes":data.len(),"requirements":{"serializer_revision":1,"portable":true,"packages":{}},"reused":false,"data_b64":STANDARD.encode(data)})
}

fn capture() -> Value {
    let mut alias = entry("shared", "json.strict.v1", "builtins.list", b"[1,2]");
    alias["alias_of"] = "items".into();
    json!({"schema":WORKER,"python":{"major_minor":"3.13","implementation":"CPython","version":"3.13.15"},
        "platform":{"system":"Darwin","machine":"arm64","release":"24.6.0","python_executable_name":"python"},
        "serializer_registry":registry(),"values":[entry("blob","bytes.v1","builtins.bytes",b"hello"),
            entry("caption","text.utf8.v1","builtins.str",b"hello"),entry("items","json.strict.v1","builtins.list",b"[1,2]"),alias],
        "excluded":[{"name":"tools","type":"builtins.object","reason":"host_owned_namespace"}]})
}

fn ack() -> Value {
    json!({"schema":WORKER,"restored_names":["shared","caption","items","blob"],"removed_names":["z","a"],"namespace_reinstalled":true})
}

fn reference(m: &Value) -> &str {
    m["artifact_ref"].as_str().unwrap()
}

#[test]
fn immutable_payload_role_ledger_and_scoped_pointer_survive_reopen() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    assert!(store.latest("A")?.is_none());
    let plan = store.prepare_capture(&ctx("A"))?;
    assert_eq!(plan.request["limits"], worker_limits());
    assert_eq!(plan.request["known_values"], json!([]));
    let value = host.capture()?;
    let id = reference(&value);
    let payload: Value = serde_json::from_slice(&host.cas.read_bytes_scoped(id, "A")?)?;
    assert!(payload.get("artifact_ref").is_none());
    assert_eq!(
        payload["cell_cursor"],
        json!({"sequence":2,"execution_id":"last-in-A"})
    );
    assert_eq!(payload["artifact_refs"][0], payload["artifact_refs"][1]);
    assert_eq!(payload["artifact_refs"][2], payload["artifact_refs"][3]);
    let child = payload["artifact_refs"][0].as_str().unwrap();
    for mime in ["application/octet-stream", "text/plain; charset=utf-8"] {
        host.cas
            .stat_semantic(child, "A", mime, "kernel_capsule_value")?;
    }
    assert!(store.inspect(&ctx("B"), id).is_err());
    let inspected = store.inspect(&ctx("A"), id)?;
    assert_eq!(inspected["verified"], true);
    assert_eq!(inspected["manifest"], value);
    assert_eq!(inspected["compatibility"]["verdict"], "compatible");
    let head = store.latest("A")?.unwrap();
    assert_eq!(head["capsule_ref"], id);
    assert_eq!(head["values"], 4);
    assert_eq!(head["excluded_values"], 1);
    let Host { root, cas, db } = host;
    drop((cas, db));
    let db = Mutex::new(Connection::open(root.path().join("cells.sqlite3"))?);
    let cas = ArtifactStore::open(root.path().join("cas"))?;
    let store = CapsuleStore::new(&cas, &db)?;
    assert_eq!(store.latest("A")?.unwrap(), head);
    assert!(store.latest("B")?.is_none());
    Ok(())
}

#[test]
fn incremental_reuse_is_bound_to_the_latest_captured_parent_and_exact_cursor() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let first = host.capture()?;
    let stale = store.prepare_capture(&ctx("A"))?;
    let plan = store.prepare_capture(&ctx("A"))?;
    assert_eq!(plan.request["known_values"], first["values"]);
    let mut response = capture();
    let mut reused = response["values"][0].clone();
    reused.as_object_mut().unwrap().remove("data_b64");
    reused["artifact_ref"] = first["artifact_refs"][0].clone();
    reused["reused"] = true.into();
    response["values"][0] = reused;
    let mut invalid = response.clone();
    invalid["values"][0]["artifact_ref"] = first["artifact_refs"][2].clone();
    assert!(store
        .commit_capture(store.prepare_capture(&ctx("A"))?, &invalid)
        .is_err());
    let second = store.commit_capture(plan, &response)?;
    assert_eq!(second["parent_capsule_ref"], reference(&first));
    assert_eq!(
        second["incremental"],
        json!({"known_values":4,"reused_values":1,"materialized_values":3})
    );
    assert!(store.commit_capture(stale, &response).is_err());
    assert_eq!(
        store.latest("A")?.unwrap()["capsule_ref"],
        reference(&second)
    );
    let stale = store.prepare_capture(&ctx("A"))?;
    host.db
        .lock()
        .unwrap()
        .execute("INSERT INTO kernel_cell_ledger VALUES(4,'new','A')", [])?;
    assert!(store.commit_capture(stale, &response).is_err());
    Ok(())
}

#[test]
fn invalid_worker_claims_are_rejected_before_a_pointer_is_published() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let mut invalid = Vec::new();
    for (key, value) in [
        ("sha256", json!("00")),
        ("bytes", json!(0)),
        ("data_b64", json!("!!!!")),
        ("name", json!("tools")),
        ("name", json!("items")),
        ("name", json!("for")),
        ("name", json!("_variant1secret")),
        ("serializer", json!("cloudpickle")),
        ("alias_of", json!("shared")),
        ("bytes", json!(8_388_609)),
    ] {
        let mut response = capture();
        response["values"][0][key] = value;
        invalid.push(response);
    }
    let mut role = capture();
    role["serializer_registry"]["serializers"][0]["media_type"] = "application/json".into();
    invalid.push(role);
    let mut names = capture();
    names["values"] = Value::Array(vec![names["values"][0].clone(); 257]);
    invalid.push(names);
    let mut links = capture();
    links["values"][2]["requirements"]["container_links_v1"] = json!([[0, "shared", 2]]);
    invalid.push(links);
    let mut excluded = capture();
    excluded["excluded"] = Value::Array(vec![excluded["excluded"][0].clone(); 2049]);
    invalid.push(excluded);
    for response in invalid {
        assert!(store
            .commit_capture(store.prepare_capture(&ctx("A"))?, &response)
            .is_err());
        assert!(store.latest("A")?.is_none());
    }
    Ok(())
}

#[test]
fn manifest_identity_reference_roles_and_worker_ack_are_verified_independently() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let mut value = host.capture()?;
    let id = reference(&value).to_owned();
    value.as_object_mut().unwrap().remove("artifact_ref");
    for (key, new_value) in [
        ("runtime_profile", json!({})),
        ("platform_digest", json!("forged")),
        ("artifact_refs", json!([])),
        ("catalog_digest", json!("forged")),
        ("serializer_registry", json!({})),
    ] {
        let mut changed = value.clone();
        changed[key] = new_value;
        let forged = host
            .cas
            .put_json(&changed, "kernel_capsule_manifest", "A")?;
        assert!(store.inspect(&ctx("A"), &forged).is_err());
    }
    let wrong = host.cas.put_json(&value, "not_capsule", "B")?;
    assert_eq!(wrong, id);
    assert!(store.inspect(&ctx("B"), &wrong).is_err());
    host.cas.put_json(&value, "kernel_capsule_manifest", "B")?;
    host.cas.put_bytes(
        b"hello",
        "application/octet-stream",
        "kernel_capsule_value",
        "B",
    )?;
    host.cas
        .put_bytes(b"hello", "text/plain; charset=utf-8", "untrusted", "B")?;
    host.cas
        .put_bytes(b"[1,2]", "application/json", "kernel_capsule_value", "B")?;
    assert!(store.inspect(&ctx("B"), &wrong).is_err());
    let head = store.latest("A")?.unwrap();
    for (key, replacement) in [
        ("schema", json!("bad")),
        ("restored_names", json!(["blob"])),
        ("namespace_reinstalled", json!(false)),
        ("removed_names", json!([1])),
    ] {
        let mut response = ack();
        response[key] = replacement;
        let plan = store.prepare_restore(&ctx("A"), &id, &registry(), true)?;
        let error = store.complete_restore(plan, &response).unwrap_err();
        assert_eq!(error.to_string(), "capsule_restore_unknown_effect");
        assert_eq!(store.latest("A")?.unwrap(), head);
    }
    Ok(())
}

#[test]
fn fork_checks_target_codecs_before_granting_and_preserves_semantic_roles() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let manifest = host.capture()?;
    let id = reference(&manifest);
    let mut disabled = registry();
    for codec in disabled["serializers"].as_array_mut().unwrap() {
        codec["available"] = false.into();
    }
    assert!(store
        .prepare_fork("A", &ctx("A"), id, &registry(), false)
        .is_err());
    assert!(store
        .prepare_fork("A", &ctx("B"), id, &disabled, false)
        .is_err());
    assert!(host.cas.list_scope("B", 10, "")?.is_empty());
    let mut target = ctx("B");
    target.generation = 7;
    host.cas
        .put_bytes(b"hello", "application/json", "untrusted", "A")?;
    let plan = store.prepare_fork("A", &target, id, &registry(), false)?;
    assert_eq!(plan.origin_generation, 1);
    assert_eq!(plan.request["schema"], WORKER);
    assert!(plan.request["values"][0].get("artifact_ref").is_none());
    assert_eq!(plan.request["values"][3]["alias_of"], "items");
    assert_eq!(plan.request["values"][0]["data_b64"], "aGVsbG8=");
    let granted = manifest["artifact_refs"][0].as_str().unwrap();
    assert!(host
        .cas
        .stat_semantic(granted, "B", "application/json", "untrusted")
        .is_err());
    assert_eq!(store.inspect(&target, id)?["verified"], true);
    assert!(store.latest("B")?.is_none());
    let result = store.complete_restore(plan, &ack())?;
    assert_eq!(result["source_runtime_chat_id"], "A");
    assert_eq!(result["target_runtime_chat_id"], "B");
    assert_eq!(result["granted_artifact_refs"].as_array().unwrap().len(), 5);
    assert_eq!(result["restore"]["removed_names"], json!(["a", "z"]));
    assert_eq!(result["restore"]["lineage"]["persisted"], true);
    assert_eq!(result["restore"]["kernel_generation"], 7);
    assert_eq!(store.latest("B")?.unwrap()["capsule_ref"], id);
    assert_ne!(
        store.latest("A")?.unwrap()["lineage_ref"],
        store.latest("B")?.unwrap()["lineage_ref"]
    );
    Ok(())
}

#[test]
fn partial_compatibility_skips_unavailable_values_and_acknowledged_effects_are_not_replayed(
) -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let value = host.capture()?;
    let mut selected = registry();
    selected["serializers"][2]["revision"] = 2.into();
    let plan = store.prepare_restore(&ctx("A"), reference(&value), &selected, true)?;
    assert_eq!(plan.compatibility["verdict"], "partial");
    assert_eq!(plan.request["values"].as_array().unwrap().len(), 2);
    let mut response = ack();
    response["restored_names"] = json!(["caption", "blob"]);
    let newer = host.capture()?;
    let receipt = store.complete_restore(plan, &response)?;
    assert_eq!(receipt["skipped_names"], json!(["items", "shared"]));
    assert_eq!(receipt["lineage"]["persisted"], false);
    assert_eq!(receipt["namespace_reinstalled"], true);
    assert_eq!(
        store.latest("A")?.unwrap()["capsule_ref"],
        reference(&newer)
    );
    Ok(())
}

#[test]
fn sealed_ledger_rejects_forged_heads_and_untrusted_cas_pointer_precedence() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    host.capture()?;
    let prior = store.latest("A")?.unwrap();
    host.cas.put_json(&json!({"schema":"variant1.kernel-capsule-pointer.v1","runtime_chat_id":"A","capsule_ref":"garbage"}),"kernel_capsule_pointer","A")?;
    assert_eq!(store.latest("A")?.unwrap(), prior);
    let db = host.db.lock().unwrap();
    assert!(db
        .execute("UPDATE kernel_capsule_lineage SET mac=zeroblob(32)", [])
        .is_err());
    assert!(db
        .execute("DELETE FROM kernel_capsule_lineage", [])
        .is_err());
    db.execute("INSERT INTO kernel_capsule_lineage(chat_id,revision,capsule_ref,pointer_ref,previous_pointer,mac)
        SELECT 'B',revision,capsule_ref,'forged',previous_pointer,mac FROM kernel_capsule_lineage WHERE chat_id='A'",[])?;
    drop(db);
    assert!(store.latest("B").is_err());
    Ok(())
}

#[test]
fn authenticated_ledger_can_adopt_a_preexisting_verified_python_pointer() -> Result<()> {
    let host = Host::new()?;
    let manifest = host.capture()?;
    let pointer = json!({"schema":"variant1.kernel-capsule-pointer.v1","runtime_chat_id":"A",
        "origin_runtime_chat_id":"A","capsule_ref":reference(&manifest),"capsule_id":manifest["capsule_id"],
        "kernel_generation":1,"recorded_at":1.0,"reason":"capture"});
    let legacy = host.cas.put_json(&pointer, "kernel_capsule_pointer", "A")?;
    let db = Mutex::new(Connection::open_in_memory()?);
    let store = CapsuleStore::new(&host.cas, &db)?;
    assert_eq!(store.latest("A")?.unwrap()["lineage_ref"], legacy);
    let next = store.commit_capture(store.prepare_capture(&ctx("A"))?, &capture())?;
    assert_eq!(next["parent_capsule_ref"], reference(&manifest));
    assert_ne!(store.latest("A")?.unwrap()["lineage_ref"], legacy);
    Ok(())
}

#[test]
#[ignore = "requires backend CPython for real worker capture and restore"]
fn real_python_worker_roundtrip_preserves_shared_identity_binary_and_exclusions() -> Result<()> {
    let host = Host::new()?;
    let backend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let worker = |op: &str, request: &Value| -> Result<Value> {
        fs::write(
            host.root.path().join("input.json"),
            serde_json::to_vec(request)?,
        )?;
        let run=Command::new(&python).current_dir(host.root.path()).args(["-B","-I","-c",r#"
import json,sys
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
from kernel_runtime.capsule_worker import KernelCapsuleWorker
from kernel_runtime.capsules import KernelCapsuleManifest
from core_invariants import canonical_digest
request=json.loads(Path('input.json').read_text(encoding='utf-8'))
if sys.argv[2]=='verify':
    recovered=KernelCapsuleManifest.from_dict(request)
    assert canonical_digest(recovered.to_payload())==request['artifact_ref'].split('/')[-1]
    print(json.dumps({'ok':True}))
else:
    node={'n':42}
    shared=[node,node]
    state={'a':shared,'b':shared,'c':node,'data':b'\x00\xff','x':(1,'中文'),'tools':object(),'skip':lambda:1}
    ctx=SimpleNamespace(namespace=state,runtime_profile={})
    worker=KernelCapsuleWorker(ctx,reinstall_namespace=lambda doc:None,document={})
    if sys.argv[2]=='restore':
        ctx.namespace={'stale':True,'tools':None}
        response=worker.restore(request)
        state=ctx.namespace
        assert state['a'] is state['b'] and state['a'][0] is state['a'][1] is state['c']
        assert state['x']==(1,'中文') and state['data']==b'\x00\xff' and 'stale' not in state
    else:
        response=worker.capture(request)
    print(json.dumps(response))
"#]).arg(&backend).arg(op).output()?;
        ensure!(
            run.status.success(),
            "Python capsule operation failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        Ok(serde_json::from_slice(&run.stdout)?)
    };
    let store = host.store()?;
    let plan = store.prepare_capture(&ctx("A"))?;
    let response = worker("capture", &plan.request)?;
    let first = store.commit_capture(plan, &response)?;
    assert_eq!(worker("verify", &first)?["ok"], true);
    let plan = store.prepare_capture(&ctx("A"))?;
    let response = worker("capture", &plan.request)?;
    let second = store.commit_capture(plan, &response)?;
    assert_eq!(second["incremental"]["reused_values"], 5);
    assert_eq!(second["excluded_values"].as_array().unwrap().len(), 2);
    let restore = store.prepare_restore(
        &ctx("A"),
        reference(&second),
        &response["serializer_registry"],
        true,
    )?;
    let ack = worker("restore", &restore.request)?;
    let receipt = store.complete_restore(restore, &ack)?;
    assert_eq!(receipt["lineage"]["persisted"], true);
    assert_eq!(receipt["removed_names"], json!(["stale"]));
    Ok(())
}

#[test]
fn stale_generation_never_moves_lineage_and_new_unsigned_pointers_are_ignored() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let first = host.capture()?;
    let before = store.latest("A")?.unwrap();
    let plan = store.prepare_capture(&ctx("A"))?;
    host.db.lock().unwrap().execute_batch(
        "CREATE TABLE kernel_generation_watermark(chat_id TEXT PRIMARY KEY,generation INTEGER);
        INSERT INTO kernel_generation_watermark VALUES('A',2)",
    )?;
    assert!(store.commit_capture(plan, &capture()).is_err());
    assert!(store.prepare_capture(&ctx("A")).is_err());
    assert!(store
        .prepare_restore(&ctx("A"), reference(&first), &registry(), true)
        .is_err());
    assert_eq!(store.latest("A")?.unwrap(), before);
    let mut current = ctx("A");
    current.generation = 2;
    let restore = store.prepare_restore(&current, reference(&first), &registry(), true)?;
    host.db
        .lock()
        .unwrap()
        .execute("UPDATE kernel_generation_watermark SET generation=3", [])?;
    assert_eq!(
        store.complete_restore(restore, &ack())?["lineage"]["persisted"],
        false
    );
    assert_eq!(store.latest("A")?.unwrap(), before);
    host.cas.put_json(&json!({"schema":"variant1.kernel-capsule-pointer.v1","runtime_chat_id":"B","capsule_ref":reference(&first)}),"kernel_capsule_pointer","B")?;
    assert!(store.latest("B")?.is_none());
    Ok(())
}

fn checkpoint(manifest: &Value) -> Value {
    json!({"runtime_chat_id":"A","kernel_generation":1,"status":"captured","boundary":"operator_restart",
        "capsule_ref":reference(manifest),"reason":"","values":4,"excluded_values":1})
}

#[test]
fn continuity_is_disabled_by_default_opt_in_is_scoped_and_actor_is_durable() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let initial = store.continuity_status("A")?;
    assert_eq!(initial["schema"], "variant1.kernel-continuity.v1");
    assert_eq!(initial["policy"]["source"], "global_default");
    assert_eq!(initial["policy"]["effective"]["checkpoint_enabled"], false);
    assert_eq!(initial["policy"]["effective"]["restore_on_boot"], false);
    assert_eq!(
        initial["policy"]["effective"]["reasons"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    for key in [
        "latest_checkpoint",
        "latest_recoverable_checkpoint",
        "latest_auto_restore",
        "latest_capsule",
    ] {
        assert!(initial[key].is_null());
    }
    let actor = json!({"principal_actor_id":"model","run_id":"run 1"});
    let status = store.configure("A", &json!({"restore_on_boot":true,"configured_by":actor}))?;
    assert_eq!(status["policy"]["source"], "chat_override");
    assert_eq!(status["policy"]["effective"]["checkpoint_enabled"], true);
    assert_eq!(status["policy"]["effective"]["restore_on_boot"], true);
    let doc = &status["policy"]["override"];
    assert_eq!(doc["configured_by"], actor);
    assert_eq!(doc["revision"], 1);
    host.cas.stat_semantic(
        doc["evidence_ref"].as_str().unwrap(),
        "A",
        "application/json",
        "kernel_continuity_policy",
    )?;
    assert_eq!(store.policy("B")?["source"], "global_default");
    let repeated = store.configure("A", &json!({"restore_on_boot":true}))?;
    assert_eq!(repeated["policy"]["override"]["revision"], 2);
    assert_ne!(
        repeated["policy"]["override"]["evidence_ref"],
        doc["evidence_ref"]
    );
    let db = Mutex::new(Connection::open(host.root.path().join("cells.sqlite3"))?);
    let reopened = CapsuleStore::new(&host.cas, &db)?;
    assert_eq!(reopened.policy("A")?, repeated["policy"]);
    let disabled = reopened.configure("A", &json!({"checkpoint_enabled":false}))?;
    assert_eq!(disabled["policy"]["override"]["revision"], 3);
    assert_eq!(disabled["policy"]["effective"]["restore_on_boot"], false);
    let reset = reopened.configure("A", &json!({"inherit_defaults":true}))?;
    assert_eq!(reset["policy"]["override"]["revision"], 4);
    assert_eq!(reset["policy"]["override"]["mode"], "inherit");
    assert_eq!(reset["policy"]["source"], "global_default");
    assert_eq!(reset["policy"]["effective"], initial["policy"]["effective"]);
    Ok(())
}

#[test]
fn operator_defaults_follow_current_settings_across_override_and_inheritance() -> Result<()> {
    let host = Host::new()?;
    let reasons = ["operator_release".to_owned()];
    let store = host.store()?.with_defaults(true, true, Some(&reasons));
    let initial = store.policy("A")?;
    assert_eq!(initial["source"], "global_default");
    assert_eq!(
        initial["effective"],
        json!({
            "checkpoint_enabled":true, "restore_on_boot":true, "reasons":["operator_release"]
        })
    );
    let disabled = store.configure("A", &json!({"checkpoint_enabled":false}))?;
    assert_eq!(disabled["policy"]["effective"]["checkpoint_enabled"], false);
    assert_eq!(disabled["policy"]["effective"]["restore_on_boot"], false);
    assert_eq!(disabled["policy"]["defaults"], initial["effective"]);
    assert_eq!(store.policy("B")?["effective"], initial["effective"]);
    let changed = host.store()?.with_defaults(true, false, Some(&[]));
    let pinned = changed.policy("A")?;
    assert_eq!(pinned["source"], "chat_override");
    assert_eq!(pinned["effective"]["checkpoint_enabled"], false);
    assert_eq!(pinned["effective"]["reasons"], json!([]));
    let reset = changed.configure("A", &json!({"inherit_defaults":true}))?;
    assert_eq!(reset["policy"]["source"], "global_default");
    assert_eq!(
        reset["policy"]["effective"],
        json!({
            "checkpoint_enabled":true, "restore_on_boot":false, "reasons":[]
        })
    );
    assert_eq!(store.policy("A")?["effective"], initial["effective"]);
    let defaults = host
        .store()?
        .with_defaults(false, false, None)
        .policy("A")?;
    assert_eq!(defaults["effective"]["checkpoint_enabled"], false);
    assert_eq!(defaults["effective"]["restore_on_boot"], false);
    assert_eq!(
        defaults["effective"]["reasons"].as_array().unwrap().len(),
        7
    );
    assert_eq!(defaults["override"], reset["policy"]["override"]);
    Ok(())
}

#[test]
fn malformed_policy_input_and_failed_writes_never_enable_restore() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    for (options, expected) in [
        (json!({}), "continuity_policy_empty"),
        (json!({"checkpoint_enabled":1}), "continuity_policy_invalid"),
        (
            json!({"restore_on_boot":"false"}),
            "continuity_policy_invalid",
        ),
        (
            json!({"inherit_defaults":null}),
            "continuity_policy_invalid",
        ),
        (
            json!({"inherit_defaults":true,"checkpoint_enabled":false}),
            "continuity_policy_conflict",
        ),
        (
            json!({"checkpoint_enabled":false,"restore_on_boot":true}),
            "continuity_policy_conflict",
        ),
        (
            json!({"restore_on_boot":true,"configured_by":"user"}),
            "continuity_actor_invalid",
        ),
        (
            json!({"restore_on_boot":true,"configured_by":{"id":"α".repeat(4096)}}),
            "continuity_actor_too_large",
        ),
    ] {
        assert_eq!(
            store.configure("A", &options).unwrap_err().to_string(),
            expected
        );
    }
    assert_eq!(store.policy("A")?["source"], "global_default");
    host.db.lock().unwrap().execute_batch("CREATE TRIGGER fail_continuity_policy BEFORE INSERT ON kernel_continuity_evidence
        WHEN NEW.role='kernel_continuity_policy' BEGIN SELECT RAISE(ABORT,'injected policy failure'); END;")?;
    assert_eq!(
        store
            .configure("A", &json!({"restore_on_boot":true}))
            .unwrap_err()
            .to_string(),
        "continuity_policy_persistence_failed"
    );
    assert_eq!(store.policy("A")?["effective"]["restore_on_boot"], false);
    host.db
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_continuity_policy;")?;
    let fixed = store.configure("A", &json!({"checkpoint_enabled":true}))?;
    assert_eq!(fixed["policy"]["override"]["revision"], 1);
    assert_eq!(fixed["policy"]["effective"]["restore_on_boot"], false);
    Ok(())
}

#[test]
fn malformed_legacy_policy_falls_back_to_disabled_and_valid_replacement_wins() -> Result<()> {
    let host = Host::new()?;
    let prior=host.cas.put_json(&json!({"schema":"variant1.kernel-continuity-policy.v1","runtime_chat_id":"A",
        "revision":77,"policy_id":"continuity_test","recorded_at":1.0,"mode":"override","checkpoint_enabled":false,
        "restore_on_boot":true,"configured_by":{}}),"kernel_continuity_policy","A")?;
    let store = host.store()?.with_defaults(true, true, None);
    let state = store.policy("A")?;
    assert_eq!(state["source"], "global_fallback");
    assert_eq!(state["override"]["evidence_ref"], prior);
    assert_eq!(state["override"]["mode"], "unavailable");
    assert_eq!(state["effective"]["restore_on_boot"], false);
    let fixed = store.configure("A", &json!({"checkpoint_enabled":true}))?;
    assert_eq!(fixed["policy"]["source"], "chat_override");
    assert_eq!(fixed["policy"]["override"]["revision"], 1);
    host.cas.put_json(&json!({"schema":"variant1.kernel-continuity-policy.v1","runtime_chat_id":"A",
        "revision":99,"policy_id":"continuity_spoof","recorded_at":1.0,"mode":"override","checkpoint_enabled":true,
        "restore_on_boot":true,"configured_by":{}}),"kernel_continuity_policy","A")?;
    let blocked = store.policy("A")?;
    assert_eq!(blocked["source"], "global_fallback");
    assert_eq!(blocked["effective"]["checkpoint_enabled"], false);
    assert_eq!(blocked["effective"]["restore_on_boot"], false);
    assert_eq!(
        blocked["override"]["reason"],
        "continuity_policy_unverified_change"
    );
    assert_eq!(
        blocked["override"]["evidence_ref"],
        fixed["policy"]["override"]["evidence_ref"]
    );
    assert_eq!(blocked["override"]["revision"], 1);
    let repaired = store.configure("A", &json!({"inherit_defaults":true}))?;
    assert_eq!(repaired["policy"]["override"]["revision"], 2);
    assert_eq!(repaired["policy"]["effective"]["restore_on_boot"], true);
    assert_eq!(store.policy("A")?, repaired["policy"]);
    Ok(())
}

#[test]
fn checkpoint_attempt_evidence_is_separate_from_outcome_and_prior_chain_is_bounded() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let captured = host.capture()?;
    let mut forged = checkpoint(&captured);
    forged["previous_recoverable"] = json!({"capsule_ref":"forged","evidence_ref":"forged"});
    forged["attempt_ref"] = "forged".into();
    let first = store.save_checkpoint(&forged)?;
    assert_ne!(first["attempt_ref"], "forged");
    assert_ne!(first["attempt_ref"], first["evidence_ref"]);
    assert!(first.get("previous_recoverable").is_none());
    assert_eq!(store.latest_checkpoint("A")?.unwrap(), first);
    assert!(store.latest_checkpoint("B")?.is_none());
    for (field, role) in [
        ("attempt_ref", "kernel_checkpoint_attempt"),
        ("evidence_ref", "kernel_checkpoint_outcome"),
    ] {
        let reference = first[field].as_str().unwrap();
        host.cas
            .stat_semantic(reference, "A", "application/json", role)?;
        assert!(host.cas.stat(reference, Some("B"), false).is_err());
    }
    let second = store.save_checkpoint(&checkpoint(&host.capture()?))?;
    assert_eq!(
        second["previous_recoverable"]["evidence_ref"],
        first["evidence_ref"]
    );
    for status in ["skipped", "failed", "not_requested"] {
        let next = store.save_checkpoint(
            &json!({"runtime_chat_id":"A","status":status,"boundary":"operator_restart",
            "reason":"kernel_not_live","kernel_generation":0,"capsule_ref":null}),
        )?;
        assert_eq!(
            next["previous_recoverable"]["evidence_ref"],
            second["evidence_ref"]
        );
        assert!(next["previous_recoverable"]
            .get("previous_recoverable")
            .is_none());
        let state = store.continuity_status("A")?;
        assert_eq!(state["latest_checkpoint"], next);
        assert_eq!(
            state["latest_recoverable_checkpoint"],
            next["previous_recoverable"]
        );
    }
    assert_eq!(
        host.cas
            .list_scope("A", 10, "kernel_checkpoint_attempt")?
            .len(),
        2
    );
    Ok(())
}

#[test]
fn missing_checkpoint_receipt_fences_auto_restore_after_reopen_and_keeps_previous_recoverable(
) -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let first = store.save_checkpoint(&checkpoint(&host.capture()?))?;
    let later = host.capture()?;
    host.db.lock().unwrap().execute_batch("CREATE TRIGGER fail_checkpoint_receipt BEFORE INSERT ON kernel_continuity_evidence
        WHEN NEW.role='kernel_checkpoint_outcome' BEGIN SELECT RAISE(ABORT,'injected checkpoint failure'); END;")?;
    let refused = store.save_checkpoint(&checkpoint(&later))?;
    assert_eq!(refused["status"], "failed");
    assert_eq!(refused["reason"], "checkpoint_receipt_write_failed");
    assert_eq!(refused["persistence"]["status"], "failed");
    let db = Mutex::new(Connection::open(host.root.path().join("cells.sqlite3"))?);
    let reopened = CapsuleStore::new(&host.cas, &db)?;
    let state = reopened.continuity_status("A")?;
    assert_eq!(state["latest_checkpoint"]["status"], "failed");
    assert_eq!(
        state["latest_checkpoint"]["reason"],
        "checkpoint_receipt_missing"
    );
    assert_eq!(
        state["latest_checkpoint"]["attempt_ref"],
        refused["attempt_ref"]
    );
    assert_eq!(state["latest_capsule"]["capsule_ref"], reference(&later));
    assert_eq!(
        state["latest_recoverable_checkpoint"]["evidence_ref"],
        first["evidence_ref"]
    );
    db.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_checkpoint_receipt;")?;
    let retried = reopened.save_checkpoint(&checkpoint(&later))?;
    assert_eq!(retried["status"], "captured");
    assert_eq!(
        retried["previous_recoverable"]["evidence_ref"],
        first["evidence_ref"]
    );
    assert_eq!(reopened.latest_checkpoint("A")?.unwrap(), retried);
    Ok(())
}

#[test]
fn auto_restore_evidence_requires_an_older_matching_checkpoint_and_scope() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let saved = host.capture()?;
    let mut wrong = checkpoint(&saved);
    wrong["runtime_chat_id"] = "B".into();
    assert!(store.save_checkpoint(&wrong).is_err());
    wrong["runtime_chat_id"] = "A".into();
    wrong["kernel_generation"] = 2.into();
    assert!(store.save_checkpoint(&wrong).is_err());
    let receipt = store.save_checkpoint(&checkpoint(&saved))?;
    let mut result = json!({"runtime_chat_id":"A","kernel_generation":1,"status":"restored","reason":"",
        "capsule_ref":reference(&saved),"checkpoint_evidence_ref":receipt["evidence_ref"],"restored_names":["blob"]});
    assert!(store.save_auto_restore(&result).is_err());
    result["kernel_generation"] = 2.into();
    let restored = store.save_auto_restore(&result)?;
    assert_eq!(
        restored["schema"],
        "variant1.kernel-auto-restore-outcome.v1"
    );
    assert_eq!(
        store.continuity_status("A")?["latest_auto_restore"],
        restored
    );
    assert!(store.continuity_status("B")?["latest_auto_restore"].is_null());
    result["checkpoint_evidence_ref"] = "bad".into();
    assert!(store.save_auto_restore(&result).is_err());
    let skipped=store.save_auto_restore(&json!({"runtime_chat_id":"B","kernel_generation":1,"status":"skipped","reason":"checkpoint_absent","capsule_ref":null}))?;
    assert_eq!(
        store.continuity_status("B")?["latest_auto_restore"],
        skipped
    );
    Ok(())
}

#[test]
fn silently_dropped_attempt_never_claims_a_checkpoint_and_known_good_previous_survives(
) -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?;
    let prior = store.save_checkpoint(&checkpoint(&host.capture()?))?;
    host.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER ignore_attempt BEFORE INSERT ON kernel_continuity_evidence
         WHEN NEW.role='kernel_checkpoint_attempt' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let result = store.save_checkpoint(&checkpoint(&host.capture()?))?;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["reason"], "checkpoint_attempt_write_failed");
    let state = store.continuity_status("A")?;
    assert_eq!(state["latest_checkpoint"], result);
    assert_eq!(
        state["latest_recoverable_checkpoint"]["evidence_ref"],
        prior["evidence_ref"]
    );
    Ok(())
}

#[test]
fn continuity_evidence_authentication_rejects_record_substitution_across_chats() -> Result<()> {
    let host = Host::new()?;
    let store = host.store()?.with_defaults(true, true, None);
    store.configure("A", &json!({"restore_on_boot":true}))?;
    store.save_checkpoint(&checkpoint(&host.capture()?))?;
    let db = host.db.lock().unwrap();
    assert!(db
        .execute("UPDATE kernel_continuity_evidence SET chat_id='B'", [])
        .is_err());
    assert!(db
        .execute("DELETE FROM kernel_continuity_evidence", [])
        .is_err());
    db.execute(
        "INSERT INTO kernel_continuity_evidence(ordinal,chat_id,role,artifact_ref,mac)
         SELECT ordinal+100,'B',role,artifact_ref,mac FROM kernel_continuity_evidence WHERE chat_id='A'",[]
    )?;
    drop(db);
    let state = store.continuity_status("B")?;
    assert_eq!(state["policy"]["source"], "global_fallback");
    assert_eq!(state["policy"]["effective"]["checkpoint_enabled"], false);
    assert_eq!(state["policy"]["effective"]["restore_on_boot"], false);
    assert!(store
        .configure("B", &json!({"inherit_defaults":true}))
        .is_err());
    assert_eq!(store.policy("B")?, state["policy"]);
    assert_eq!(state["latest_checkpoint"]["status"], "unavailable");
    assert!(state["latest_recoverable_checkpoint"].is_null());
    Ok(())
}

#[test]
fn signed_prior_catalog_captures_survive_a_native_upgrade_without_accepting_imports() -> Result<()>
{
    let host = Host::new()?;
    let store = host.store()?;
    let first = host.capture()?;
    let id = reference(&first);
    let _newer = host.capture()?;
    let updated = |chat| CapsuleContext {
        catalog_release_id: "catalog-2".into(),
        ..ctx(chat)
    };
    assert_eq!(
        store.inspect(&updated("A"), id)?["checkpoint_review_required"],
        false
    );
    let plan = store.prepare_restore(&updated("A"), id, &registry(), true)?;
    assert_eq!(
        store.complete_restore(plan, &ack())?["restored_names"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        store.inspect(&updated("A"), id)?["checkpoint_review_required"],
        false
    );
    let fork = store.prepare_fork("A", &updated("B"), id, &registry(), false)?;
    let result = store.complete_restore(fork, &ack())?;
    assert_eq!(result["restore"]["lineage"]["persisted"], true);
    assert_eq!(
        store.inspect(&updated("B"), id)?["checkpoint_review_required"],
        false
    );
    let db = Mutex::new(Connection::open_in_memory()?);
    let imported = CapsuleStore::new(&host.cas, &db)?;
    assert_eq!(
        imported.inspect(&updated("A"), id)?["checkpoint_review_required"],
        true
    );
    Ok(())
}
