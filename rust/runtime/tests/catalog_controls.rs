use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Command, sync::Arc};
use variant1_runtime::{catalog::Catalog, mutation::storage::Storage};

fn descriptors() -> Vec<Value> {
    vec![
        json!({"category_id":"build","alias":"read_file","description":"Read files by path.","params":{"path":{"type":"string","required":true}}}),
        json!({"category_id":"build","alias":"run_command","description":"Run a command in a managed process."}),
        json!({"category_id":"explore","alias":"computer","methods":[{"name":"list_windows"},{"name":"observe"},{"name":"click"},{"name":"type_text"}]}),
        json!({"category_id":"operate","alias":"connectors","description":"Use registered MCP tools.","methods":[{"name":"search","params":{"query":{"type":"string","required":true}}}]}),
        json!({"category_id":"operate","alias":"peers","methods":[{"name":"inspect_message","description":"Open a peer message."}]}),
    ]
}

fn hint() -> Value {
    json!({"kind":"tool","name":"environment_exec","server_id":"fixture","descriptor":{
        "description":"Run shell commands in the authoritative isolated Docker task environment.",
        "authorization":"private",
        "inputSchema":{"properties":{"command":{"type":"string","description":"Execute a command in the container."}}}
    }})
}

fn catalog(root: &Path) -> Result<Catalog> {
    let catalog = Catalog::open(root, descriptors())?;
    catalog.set_connector_catalog(Arc::new(|chat| {
        Ok(if chat == "connected" {
            vec![hint()]
        } else {
            vec![]
        })
    }))?;
    Ok(catalog)
}

#[test]
fn prompt_considers_the_first_dominant_hit_only_with_matching_authority() -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let initial = catalog.runtime_prompt_projection(
        "private-chat",
        1,
        "use run_command to inspect the project",
        false,
    )?;
    assert_eq!(initial["mount_revision"], 0);
    let weak =
        catalog.runtime_prompt_projection("private-chat", 1, "please help me with this", true)?;
    assert_eq!(weak["auto_mounted"], false);
    let selected = catalog.runtime_prompt_projection(
        "private-chat",
        1,
        "use run_command to inspect the project",
        true,
    )?;
    assert_eq!(selected["auto_mounted"], true);
    assert_eq!(selected["selected_category_id"], "build");
    let state = catalog.snapshot("private-chat", 1)?;
    assert_eq!(
        state["mount_history"][0]["reason"],
        "host_ranked_auto_select"
    );
    assert!(!state.to_string().contains("ref_id"));
    let next =
        catalog.runtime_prompt_projection("private-chat", 1, "start a background service", true)?;
    assert_eq!(next["stable"], initial["stable"]);
    assert_ne!(next["turn"], initial["turn"]);
    assert!(!next["stable"].as_str().unwrap().contains("private-chat"));
    assert!(next["turn"]
        .as_str()
        .unwrap()
        .contains("Two execution cells"));
    assert!(next["turn"]
        .as_str()
        .unwrap()
        .contains("metadata['owner']['scope']"));
    assert!(next["turn"]
        .as_str()
        .unwrap()
        .contains("tools.read_file(path)"));
    let async_task = catalog.runtime_prompt_projection(
        "private-chat",
        1,
        "restart the background asyncio task",
        true,
    )?;
    assert!(!async_task["turn"]
        .as_str()
        .unwrap()
        .contains("Two execution cells"));
    catalog.select("private-chat", "explore")?;
    let switched = catalog.runtime_prompt_projection("private-chat", 1, "read_file", true)?;
    assert_eq!(switched["selected_category_id"], "explore");
    assert!(switched["turn"].as_str().unwrap().contains("DesktopView"));
    assert!(!switched["turn"]
        .as_str()
        .unwrap()
        .contains("tools.read_file("));
    let a = catalog.top_k("connected", 1, "isolated Docker environment", 1)?;
    assert_eq!(a[0]["live_connector"], true);
    assert!(!a.to_string().contains("private"));
    let other = catalog.top_k("private-chat", 1, "isolated Docker environment", 5)?;
    assert!(!other.to_string().contains("environment_exec"));
    let connected =
        catalog.runtime_prompt_projection("connected", 1, "isolated Docker environment", true)?;
    assert_eq!(connected["selected_category_id"], "operate");
    assert!(catalog
        .set_connector_catalog(Arc::new(|_| Ok(vec![])))
        .is_err());
    assert!(catalog.top_k("private-chat", 1, "tools", 0).is_err());
    Ok(())
}

#[test]
fn reset_revokes_saved_proxies_and_blocks_accidental_first_mount() -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let saved = catalog.mount("chat", "build", 2)?;
    let old = saved.document["capabilities"][0].clone();
    catalog.mount("chat", "operate", 2)?;
    let result = catalog.reset("chat", 2)?;
    assert_eq!(result["schema"], "variant1.astb.mount-reset.v1");
    assert_eq!(result["mutation_reset"]["reason"], "disabled_by_chat");
    assert!(saved.resolve(&old).is_err());
    let still_reset = catalog.runtime_prompt_projection("chat", 2, "run_command", true)?;
    assert!(still_reset["selected_category_id"].is_null());
    let fresh = catalog.mount("chat", "build", 2)?;
    assert_eq!(fresh.document["retained_category_ids"], json!(["build"]));
    assert_ne!(old["ref_id"], fresh.document["capabilities"][0]["ref_id"]);
    assert!(fresh.resolve(&old).is_err());
    let mut forged = old;
    forged["mount_revision"] = fresh.document["mount_revision"].clone();
    assert!(fresh.resolve(&forged).is_err());
    assert_eq!(
        fresh.resolve(&fresh.document["capabilities"][0])?,
        "read_file"
    );
    Ok(())
}

#[test]
fn structural_changes_require_an_explicit_current_release_and_revision() -> Result<()> {
    let root = tempfile::tempdir()?;
    let previous = catalog(root.path())?;
    let saved = previous.mount("chat", "build", 3)?;
    let mut update = descriptors();
    update[0]["schema_revision"] = "new".into();
    let next = Catalog::open(root.path(), update)?;
    assert!(next.mount("chat", "", 3).is_err());
    assert_eq!(
        previous.snapshot("chat", 3)?["selected_category_id"],
        "build"
    );
    assert!(next.structural_rebase("chat", "wrong", 1).is_err());
    assert!(next
        .structural_rebase("chat", previous.release_id(), 0)
        .is_err());
    let change = next.structural_rebase("chat", previous.release_id(), 1)?;
    assert_eq!(change["changed"], true);
    assert_eq!(change["mount_revision"], 2);
    assert!(saved.resolve(&saved.document["capabilities"][0]).is_err());
    assert!(next.snapshot("chat", 4)?["selected_category_id"].is_null());
    assert!(previous.mount("chat", "build", 3).is_err());
    assert_eq!(
        next.structural_rebase("chat", next.release_id(), 2)?["changed"],
        false
    );
    let db = Connection::open(root.path().join("kernel-mounts.sqlite3"))?;
    db.execute(
        "UPDATE catalog_layouts SET source=x'00' WHERE release_id=?1",
        [previous.release_id()],
    )?;
    assert!(catalog(root.path()).is_err());
    Ok(())
}

#[test]
fn handler_follow_is_scoped_to_static_chats() -> Result<()> {
    let root = tempfile::tempdir()?;
    let previous = catalog(root.path())?;
    previous.mount("pinned", "", 1)?;
    previous.mount("fresh", "", 1)?;
    let storage = Storage::open(root.path())?;
    storage.observe_generation("pinned", 1)?;
    storage.set_authority("pinned", true, 0, "host")?;
    let mut update = descriptors();
    update[0]["handler_revision"] = "next".into();
    let changed = Catalog::open(root.path(), update)?;
    assert!(changed.select("pinned", "explore").is_err());
    let selected = changed.runtime_prompt_projection("fresh", 1, "read_file", true)?;
    assert_eq!(selected["selected_category_id"], "build");
    let status = changed.snapshot("fresh", 1)?;
    assert_eq!(
        status["mount_history"][0]["reason"],
        "catalog_handler_follow"
    );
    assert_eq!(
        status["mount_history"][1]["reason"],
        "host_ranked_auto_select"
    );
    assert_eq!(storage.authority("pinned")?["write_enabled"], true);
    Ok(())
}

#[test]
fn differential_python_rank_auto_mount_and_real_legacy_document() -> Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    if !python.is_file() {
        eprintln!("skipping differential check because backend/.venv is absent");
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let doc = catalog.mount("connected", "", 1)?.document;
    let queries = [
        "the tools",
        "command-a55fbc777ff0",
        "read_file",
        "use run_command for this project",
        "peers.inspect_message",
        "tools.read_file",
        "isolated Docker environment",
        "list_windows",
        "search",
        "execute shell commands",
        "process files",
        "inspect a message",
    ];
    let native: Vec<u8> = Connection::open(root.path().join("kernel-mounts.sqlite3"))?.query_row(
        "SELECT source FROM catalog_layouts WHERE release_id=?1",
        [catalog.release_id()],
        |r| r.get(0),
    )?;
    let rows: Value = serde_json::from_slice(&native)?;
    let data = json!({"queries":queries,"index":doc["catalog_index"],"live":hint(),"contracts":rows["bindings"]});
    std::fs::write(root.path().join("input.json"), serde_json::to_vec(&data)?)?;
    let program = r#"
import sys, json, pathlib
sys.path.insert(0,sys.argv[1])
from types import SimpleNamespace
from session_catalog.catalog import build_catalog_document
from session_catalog.service import CatalogService
from core_invariants import canonical_json_bytes
data=json.loads(pathlib.Path('input.json').read_bytes())
catalog=build_catalog_document({})
pathlib.Path('catalog.json').write_bytes(canonical_json_bytes(catalog))
registry={}
for row in data["contracts"]:
    binding=row["binding"]
    alias=binding["alias"]
    methods=[dict(item,name=item["alias"]) for item in row["methods"]]
    registry[alias]=SimpleNamespace(name=alias,params=binding["params"],object_methods=methods,
        broker_metadata=lambda current=binding:dict(current,handler_revision="prior-handler"))
pathlib.Path("compatible.json").write_bytes(canonical_json_bytes(build_catalog_document(registry)))
del registry["computer"]
pathlib.Path("no-computer.json").write_bytes(canonical_json_bytes(build_catalog_document(registry)))
service=object.__new__(CatalogService)
service.host=SimpleNamespace(require_runtime=lambda:SimpleNamespace(extensions=SimpleNamespace(mcp=SimpleNamespace(catalog=lambda:[data['live']]))))
output=[]
for query in data["queries"]:
    hits=service.top_k(SimpleNamespace(document=catalog),query,width=5,catalog_index=data["index"])
    selected=service._confident_auto_mount_category({"top_k":hits},query)
    output.append({"hits":[[h["alias"],int(h["score"])] for h in hits],"selected":selected})
pathlib.Path("output.json").write_text(json.dumps(output))
"#;
    let result = Command::new(python)
        .args(["-I", "-B", "-c", program])
        .arg(&backend)
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .env("TEMP", root.path())
        .env("TMPDIR", root.path())
        .envs(std::env::vars_os().filter(|(k, _)| {
            k.eq_ignore_ascii_case(std::ffi::OsStr::new("SystemRoot"))
                || k.eq_ignore_ascii_case(std::ffi::OsStr::new("WINDIR"))
        }))
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let expected: Value = serde_json::from_slice(&std::fs::read(root.path().join("output.json"))?)?;
    for (i, q) in queries.iter().enumerate() {
        let ranked = catalog.top_k("connected", 1, q, 5)?;
        let hits: Value = ranked
            .as_array()
            .unwrap()
            .iter()
            .map(|r| json!([r["alias"], r["score"]]))
            .collect();
        assert_eq!(hits, expected[i]["hits"], "{q}");
        let temp = tempfile::tempdir()?;
        let session = self::catalog(temp.path())?;
        let projected = session.runtime_prompt_projection("connected", 1, q, true)?;
        assert_eq!(
            projected["selected_category_id"].as_str().unwrap_or(""),
            expected[i]["selected"],
            "{q}"
        );
    }
    let document = std::fs::read_to_string(root.path().join("catalog.json"))?;
    let digest = format!("{:x}", Sha256::digest(document.as_bytes()));
    let release = format!("astb.catalog.{}.v0", &digest[..24]);
    let path = root.path().join("astb.sqlite3");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY, lifecycle_state TEXT, action_surface TEXT, trust_profile TEXT, selected_category_id TEXT,catalog_release_id TEXT,mount_revision INTEGER);
        CREATE TABLE session_catalog_release(release_id TEXT PRIMARY KEY,content_sha256 TEXT,document_json TEXT,artifact_ref TEXT,status TEXT);")?;
    db.execute(
        "INSERT INTO session_catalog_release VALUES(?1,?2,?3,?4,'active')",
        params![
            release,
            digest,
            document,
            format!("artifact://sha256/{digest}")
        ],
    )?;
    for chat in ["legacy", "corrupt"] {
        db.execute("INSERT INTO astb_chat_runtime VALUES(?1,'active','trusted-local.v1','trusted-local.v1','explore',?2,43)",params![chat,release])?;
    }
    let install = |chat: &str, value: &Value| -> Result<String> {
        let doc = serde_json::to_string(value)?;
        let hash = format!("{:x}", Sha256::digest(doc.as_bytes()));
        let id = format!("astb.catalog.{}.v0", &hash[..24]);
        db.execute(
            "INSERT INTO session_catalog_release VALUES(?1,?2,?3,?4,'active')",
            params![id, hash, doc, format!("artifact://sha256/{hash}")],
        )?;
        db.execute("INSERT INTO astb_chat_runtime VALUES(?1,'active','trusted-local.v1','trusted-local.v1','explore',?2,43)",params![chat,id])?;
        Ok(id)
    };
    let load = |name: &str| -> Result<Value> {
        Ok(serde_json::from_slice(&std::fs::read(
            root.path().join(name),
        )?)?)
    };
    let compatible = load("compatible.json")?;
    install("enabled", &compatible)?;
    let disabled_id = install("disabled", &load("no-computer.json")?)?;
    let mut stale = vec!["legacy", "disabled"];
    for (chat, field, value) in [
        ("removed", "methods", json!([])),
        (
            "condition",
            "methods/1/condition",
            json!("allow_only_when_visible"),
        ),
        ("alias", "methods/1/alias", json!("inspect")),
        ("operation", "methods/1/operation", json!("inspect")),
        ("effect", "methods/1/effect_class", json!("read")),
        (
            "arguments",
            "methods/1/params",
            json!({"approval":{"required":true}}),
        ),
        ("tool", "bindings/0/tool_name", json!("other")),
        ("schema", "bindings/0/schema_revision", json!("older")),
        ("transport", "bindings/0/condition", json!("offline_only")),
    ] {
        let mut altered = compatible.clone();
        *altered
            .pointer_mut(&format!("/categories/1/slots/2/{field}"))
            .unwrap() = value;
        install(chat, &altered)?;
        stale.push(chat);
    }
    drop(db);
    let before = std::fs::read(&path)?;
    let old = catalog.snapshot("enabled", 1)?;
    assert_eq!(old["mount_revision"], 43);
    assert_eq!(old["selected_category_id"], "explore");
    for chat in stale {
        let status = catalog.peek(chat)?;
        assert_eq!(status["rebase_required"], true, "{chat}");
        assert!(status["catalog_index"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["enabled"] == false));
        assert!(catalog.snapshot(chat, 1).is_err(), "{chat}");
        assert!(catalog.mount(chat, "explore", 1).is_err(), "{chat}");
        assert!(catalog.select(chat, "build").is_err(), "{chat}");
    }
    assert!(catalog
        .structural_rebase("disabled", &disabled_id, 42)
        .is_err());
    let changed = catalog.structural_rebase("disabled", &disabled_id, 43)?;
    assert_eq!(changed["mount_revision"], 44);
    let blank = catalog.mount("disabled", "", 1)?;
    assert!(blank.document["selected_category_id"].is_null());
    assert_eq!(blank.document["retained_category_ids"], json!([]));
    assert!(!blank.document["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["alias"] == "computer"));
    assert!(catalog
        .structural_rebase("disabled", &disabled_id, 43)
        .is_err());
    assert_eq!(std::fs::read(&path)?, before);
    let db = Connection::open(path)?;
    db.execute("UPDATE session_catalog_release SET document_json='{}'", [])?;
    assert!(catalog.snapshot("corrupt", 1).is_err());
    Ok(())
}

#[test]
fn peek_never_mounts_adopts_refreshes_authority_or_advances_a_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let storage = Storage::open(root.path())?;
    let db = Connection::open(root.path().join("kernel-mounts.sqlite3"))?;
    let readonly = || db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let initial = readonly()?;
    let empty = catalog.peek("empty")?;
    assert_eq!(empty["source"], "absent");
    assert_eq!(empty["mount_revision"], 0);
    assert_eq!(empty["kernel_generation"], 0);
    assert_eq!(
        catalog.peek_top_k("connected", "isolated Docker environment", 1)?[0]["alias"],
        "environment_exec"
    );
    assert_eq!(
        catalog.peek_top_k("empty", "read_file", 1)?[0]["alias"],
        "read_file"
    );
    assert!(catalog.peek_top_k("empty", "read_file", 0).is_err());
    assert!(catalog.peek_top_k("empty", "read_file", 6).is_err());
    assert!(catalog
        .reset_checked("empty", 1, catalog.release_id(), 0)
        .is_err());
    assert!(!empty.to_string().contains("ref_id"));
    assert_eq!(readonly()?, initial);
    let legacy = Connection::open(root.path().join("astb.sqlite3"))?;
    legacy.execute_batch("CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY,lifecycle_state TEXT,action_surface TEXT,
        trust_profile TEXT,selected_category_id TEXT,mount_revision INTEGER,kernel_generation INTEGER);
        INSERT INTO astb_chat_runtime VALUES('old','active','trusted-local.v1','trusted-local.v1','build',12,3);
        CREATE TABLE astb_mount_history(chat_id TEXT,mount_revision INTEGER,catalog_release_id TEXT,category_id TEXT,reason TEXT,created_at REAL);
        INSERT INTO astb_mount_history VALUES('old',12,'','build','model_select',1.0);")?;
    let old = catalog.peek("old")?;
    assert!(catalog
        .reset_checked("old", 3, catalog.release_id(), 12)
        .is_err());
    assert_eq!(old["source"], "legacy");
    assert_eq!(old["selected_category_id"], "build");
    assert_eq!(old["mount_revision"], 12);
    assert_eq!(old["kernel_generation"], 3);
    assert_eq!(old["mount_history"][0]["reason"], "model_select");
    assert_eq!(old["retained_category_ids"], json!(["build"]));
    assert_eq!(readonly()?, initial);
    catalog.mount("new", "build", 8)?;
    storage.observe_generation("new", 8)?;
    let mut update = descriptors();
    update[0]["handler_revision"] = "updated".into();
    let next = Catalog::open(root.path(), update)?;
    let tracked = readonly()?;
    let status = next.peek("new")?;
    assert_eq!(status["source"], "native");
    assert_eq!(status["catalog_release_id"], catalog.release_id());
    assert_eq!(status["current_catalog_release_id"], next.release_id());
    assert_eq!(status["stale_catalog_release"], true);
    assert_eq!(status["rebase_required"], false);
    assert_eq!(status["mount_revision"], 1);
    assert_eq!(status["kernel_generation"], 8);
    assert_eq!(tracked, readonly()?);
    storage.set_authority("new", true, 0, "host")?;
    let pinned = readonly()?;
    let stale = next.peek("new")?;
    assert_eq!(next.peek_top_k("new", "read_file", 1)?, json!([]));
    assert!(next
        .reset_checked("new", 8, catalog.release_id(), 1)
        .is_err());
    assert!(next.reset_checked("new", 8, next.release_id(), 1).is_err());
    assert_eq!(stale["rebase_required"], true);
    assert_eq!(stale["rebase_hint"]["expected_mount_revision"], 1);
    assert_eq!(
        stale["rebase_hint"]["expected_release_id"],
        catalog.release_id()
    );
    assert!(stale["catalog_index"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["enabled"] == false && r["disabled_reason"] == "stale_catalog_release"));
    assert_eq!(pinned, readonly()?);
    assert!(catalog
        .reset_checked("new", 8, catalog.release_id(), 0)
        .is_err());
    assert_eq!(pinned, readonly()?);
    let reset = catalog.reset_checked("new", 8, catalog.release_id(), 1)?;
    assert_eq!(reset["mount_revision"], 2);
    assert!(catalog
        .reset_checked("new", 8, catalog.release_id(), 1)
        .is_err());
    assert_eq!(catalog.peek("new")?["mount_revision"], 2);
    Ok(())
}

#[test]
fn legacy_child_inspection_is_bounded_read_only_and_lineage_scoped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    assert_eq!(catalog.legacy_child_inspection("root", "", 20)?["total"], 0);
    let path = root.path().join("astb.sqlite3");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE astb_child_clock(id INTEGER PRIMARY KEY,revision INTEGER);
        INSERT INTO astb_child_clock VALUES(1,14);
        CREATE TABLE astb_child_handle(child_id TEXT PRIMARY KEY,parent_chat_id TEXT,child_chat_id TEXT,
        name TEXT DEFAULT 'worker',status TEXT,created_at REAL,started_at REAL,completed_at REAL,updated_at REAL,
        run_generation INTEGER DEFAULT 1,task_text TEXT DEFAULT 'test task',outcome_run_id TEXT DEFAULT '',outcome_json TEXT,
        model_route_json TEXT DEFAULT '{}',usage_rollup_state TEXT DEFAULT '',usage_rollup_error TEXT DEFAULT '',
        work_job_id TEXT DEFAULT '',error TEXT DEFAULT '',terminal_reason TEXT DEFAULT '',usage_json TEXT DEFAULT '{}',
        deletion_state TEXT DEFAULT '',deletion_error TEXT DEFAULT '',result_text TEXT DEFAULT '[child test] private report',
        project_roots_json TEXT DEFAULT '[\"scratch\"]',context_text TEXT DEFAULT 'private context');
        INSERT INTO astb_child_handle(child_id,parent_chat_id,child_chat_id,status,created_at,outcome_json) VALUES
            ('a','root','a-chat','running',1,'{}'),
            ('b','a-chat','b-chat','done',2,'{\"status\":\"blocked\"}'),
            ('c','other','c-chat','running',3,'{}');")?;
    drop(db);
    let bytes = std::fs::read(&path)?;
    let roster = catalog.legacy_child_inspection("root", "", 1)?;
    assert_eq!(roster["revision"], 14);
    assert_eq!(roster["total"], 2);
    assert_eq!(roster["blocked"], 1);
    assert_eq!(roster["active"], 1);
    assert_eq!(roster["truncated"], true);
    assert_eq!(roster["children"][0]["outcome"]["status"], "unreported");
    assert!(!roster.to_string().contains("private"));
    let detail = catalog.legacy_child_inspection("root", "b", 1)?;
    assert_eq!(detail["children"][0]["parent_child_id"], "a");
    assert_eq!(detail["children"][0]["report"], "private report");
    assert_eq!(detail["children"][0]["project_roots"], json!(["scratch"]));
    assert!(!detail.to_string().contains("private context"));
    assert_eq!(
        catalog.legacy_child_inspection("root", "c", 1000)?["children"],
        json!([])
    );
    assert_eq!(std::fs::read(&path)?, bytes);
    Ok(())
}

#[test]
fn release_status_exposes_only_bounded_public_history_and_leaves_legacy_tables_untouched(
) -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let path = root.path().join("astb.sqlite3");
    let initial = catalog.release_status("chat", "draft", 50)?;
    assert_eq!(initial["live_catalog_pointer_mutable_from_foundry"], false);
    assert_eq!(initial["evidence"], json!([]));
    assert!(!path.exists());
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE catalog_release_evidence(chat_id TEXT,draft_id TEXT,public_json TEXT,created_at REAL,payload_ref TEXT);
        CREATE TABLE catalog_release_release(release_id TEXT,draft_id TEXT,base_catalog_release_id TEXT,content_sha256 TEXT,
            artifact_ref TEXT,compatibility_json TEXT,rollback_release_id TEXT,status TEXT,approved_by TEXT,created_at REAL);
        CREATE TABLE catalog_release_pointer(channel TEXT,release_id TEXT,previous_release_id TEXT,revision INTEGER,updated_at REAL);
        CREATE TABLE catalog_release_revocation(revocation_id TEXT,release_id TEXT,reason TEXT,actor TEXT,created_at REAL);
        INSERT INTO catalog_release_release VALUES('r','draft','base','digest','artifact','{\"profile\":\"trusted-local.v1\"}','','selected_candidate','host',2);
        INSERT INTO catalog_release_pointer VALUES('candidate','r','',1,2),('live','x','',1,2);
        INSERT INTO catalog_release_revocation VALUES('revoke','previous','retired','host',1);")?;
    for (i, (chat, draft)) in [
        ("chat", "draft"),
        ("chat", "draft"),
        ("other", "draft"),
        ("chat", "other"),
    ]
    .iter()
    .enumerate()
    {
        let body = json!({"schema":"variant1.astb.foundry-evidence.v1","chat_id":chat,"draft_id":draft,
            "level":"E3","evidence_id":format!("e{i}"),"public":{"case_count":5,"source":"private",
                "compatibility":{"profile":"allowed","models":["public",{"source":"private"}],"approval_note":"private"}},"payload_ref":"private"});
        db.execute(
            "INSERT INTO catalog_release_evidence VALUES(?1,?2,?3,?4,'private')",
            params![chat, draft, body.to_string(), i],
        )?;
    }
    drop(db);
    let bytes = std::fs::read(&path)?;
    let status = catalog.release_status("chat", "draft", 1)?;
    assert_eq!(status["schema"], "variant1.astb.foundry-status.v1");
    assert_eq!(status["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(status["evidence"][0]["evidence_id"], "e1");
    assert_eq!(status["evidence"][0]["public"]["case_count"], 5);
    assert!(!status.to_string().contains("private"));
    assert_eq!(
        status["releases"][0]["compatibility"]["profile"],
        "trusted-local.v1"
    );
    assert_eq!(status["pointers"].as_array().unwrap().len(), 1);
    assert_eq!(status["revocations"][0]["actor"], "host");
    assert_eq!(status["live_catalog_pointer_mutable_from_foundry"], false);
    assert_eq!(
        catalog.release_status("", "", 100)?["evidence"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(std::fs::read(&path)?, bytes);
    Ok(())
}

#[test]
fn legacy_retention_stops_at_blank_categories_and_changed_releases_regardless_of_reason(
) -> Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = catalog(root.path())?;
    let path = root.path().join("astb.sqlite3");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE astb_chat_runtime(chat_id TEXT PRIMARY KEY,lifecycle_state TEXT,
        action_surface TEXT,trust_profile TEXT,selected_category_id TEXT,catalog_release_id TEXT,mount_revision INTEGER);
        CREATE TABLE astb_mount_history(chat_id TEXT,mount_revision INTEGER,catalog_release_id TEXT,category_id TEXT,reason TEXT,created_at REAL);
        INSERT INTO astb_chat_runtime VALUES
            ('blank','active','trusted-local.v1','trusted-local.v1','build','r1',4),
            ('roundtrip','active','trusted-local.v1','trusted-local.v1','build','r1',4);
        INSERT INTO astb_mount_history VALUES
            ('blank',1,'r1','operate','model_select',1),
            ('blank',2,'r1','','operator_reset',2),
            ('blank',3,'r1','explore','model_select',3),
            ('blank',4,'r1','build','model_select',4),
            ('roundtrip',1,'r1','operate','model_select',1),
            ('roundtrip',2,'r2','explore','handler_update',2),
            ('roundtrip',3,'r1','explore','handler_update',3),
            ('roundtrip',4,'r1','build','model_select',4),
            ('roundtrip',5,'r1','','pending_reset',5);")?;
    drop(db);
    let bytes = std::fs::read(&path)?;
    for chat in ["blank", "roundtrip"] {
        let state = catalog.peek(chat)?;
        assert_eq!(state["retained_category_ids"], json!(["explore", "build"]));
        assert_eq!(state["mount_history"].as_array().unwrap().len(), 4);
    }
    assert_eq!(std::fs::read(&path)?, bytes);
    Ok(())
}

#[test]
fn native_prompts_only_project_registered_controls_and_current_peer_semantics() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let read_only = catalog(dir.path())?;
    let query = "coordinate a peer goal";
    let projection = read_only.runtime_prompt_projection("scoped", 1, query, false)?;
    let turn = projection["turn"].as_str().unwrap();
    assert!(turn.contains("peers.inspect_message("));
    for unavailable in [
        "peers.list(",
        "peers.reply(",
        "peers.send(",
        "session.context(",
        "session.get_goal(",
    ] {
        assert!(!turn.contains(unavailable), "{turn}");
    }
    let registry = vec![
        json!({"category_id":"operate","alias":"peers","methods":[
            {"name":"list"},{"name":"send"},{"name":"inbox"},{"name":"inspect_message"},{"name":"reply"},{"name":"inspect_request"}
        ]}),
        json!({"category_id":"base","alias":"session","methods":[
            {"name":"context"},{"name":"get_goal"},{"name":"create_goal"},{"name":"update_goal"}
        ]}),
        json!({"category_id":"build","alias":"run_command"}),
        json!({"category_id":"explore","alias":"computer","methods":[{"name":"observe"}]}),
        json!({"category_id":"explore","alias":"browser","methods":[{"name":"navigate"},{"name":"read"},{"name":"screenshot"},{"name":"tabs"}]}),
    ];
    let mut typed = registry.clone();
    typed[0]["schema_revision"] = json!("variant1.peers.handles.v1");
    let older = Catalog::open(dir.path(), typed.clone())?;
    let partial = older.runtime_prompt_projection("transition", 1, query, false)?;
    let old_turn = partial["turn"].as_str().unwrap();
    assert!(!old_turn.contains("message.reply(") && old_turn.contains("dictionaries"));
    typed[0]["handler_revision"] = json!("variant1.peers.handles-handler.v1");
    let current = Catalog::open(dir.path(), typed)?;
    let upgraded = current.runtime_prompt_projection("new-handles", 1, query, false)?;
    let new_turn = upgraded["turn"].as_str().unwrap();
    for expected in [
        "message.inspect()",
        "message.reply(",
        "peer.send(",
        "['is_self']",
        "unique request ID",
    ] {
        assert!(new_turn.contains(expected), "{new_turn}");
    }
    assert!(!new_turn.contains("dictionaries"));
    let delivery = Catalog::open(dir.path(), registry)?;
    assert!(delivery
        .runtime_prompt_projection("scoped", 1, query, false)
        .is_err());
    let projection = delivery.runtime_prompt_projection("authorized", 1, query, false)?;
    let turn = projection["turn"].as_str().unwrap();
    for available in [
        "peers.reply(message_id=",
        "peers.send(target_peer_id=",
        "peers.inspect_request(",
        "['messages']",
        "session.get_goal(",
        "session.context(",
        "history.refresh(",
    ] {
        assert!(turn.contains(available), "{turn}");
    }
    for unsupported in [
        "session.report_outcome(",
        ").reply(",
        "peers.get(",
        "peer handles",
        "wake an idle",
    ] {
        assert!(!turn.contains(unsupported), "{turn}");
    }
    let _ = delivery.select("authorized", "explore")?;
    let projection =
        delivery.runtime_prompt_projection("authorized", 1, "launch a process", false)?;
    let turn = projection["turn"].as_str().unwrap();
    assert!(!turn.contains("computer.list_windows("));
    assert!(turn.contains("browser.tabs()"));
    assert!(!turn.contains("download history"));
    Ok(())
}

#[test]
fn retirement_is_shared_across_catalog_profiles_and_precedes_optional_authoring_init() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let path = root.path();
    let interactive = catalog(path)?;
    let headless = Catalog::open(path, vec![])?;
    let child = Catalog::open(
        path,
        vec![json!({"category_id":"base","alias":"session","methods":[{"name":"report_outcome"}]})],
    )?;
    let target = "childchat_one";
    let neighbor = "worker:automation:childchat_one";
    let saved = child.mount(target, "", 3)?;
    let other = headless.mount(neighbor, "", 3)?;
    let request = |descriptor: &Value| {
        let mut call = descriptor.clone();
        call["args"] = descriptor["fixed_arguments"].clone();
        call
    };
    let grant = request(&saved.document["python_apis"]["session"]["methods"][1]);
    let retained = request(&other.document["python_apis"]["session"]["methods"][0]);
    assert_eq!(saved.resolve(&grant)?, "session");
    for invalid in [
        "",
        "  ",
        " childchat_one",
        "childchat_one\n",
        "childchat_one\0",
    ] {
        assert!(interactive.retire_chat(invalid).is_err());
    }
    assert_eq!(interactive.retire_chat(target)?, 1);
    assert!(saved.resolve(&grant).is_err());
    assert!(child.mount(target, "", 3).is_err());
    assert!(child.peek(target).is_err());
    assert!(headless.select(target, "build").is_err());
    assert!(interactive
        .runtime_prompt_projection(target, 4, "read_file", true)
        .is_err());
    assert_eq!(headless.retire_chat(target)?, 0);
    assert_eq!(other.resolve(&retained)?, "session");
    assert!(!path.join("astb.sqlite3").exists());
    assert_eq!(interactive.retire_chat("not-mounted")?, 0);
    let store = Storage::open(path)?;
    for id in [target, "not-mounted"] {
        assert!(store.observe_generation(id, 4).is_err());
        assert!(store.set_authority(id, true, 0, "actor").is_err());
        assert!(Catalog::open(path, vec![])?.mount(id, "", 5).is_err());
    }
    store.observe_generation(neighbor, 3)?;
    assert_eq!(store.lease(neighbor, 3, false)?.generation, 3);
    Ok(())
}

#[test]
fn browser_actions_follow_the_bound_observation_contract_on_discovery_and_mount() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let query = "fill a web form in the browser";
    let current = json!({"category_id":"explore","alias":"browser",
        "schema_revision":"variant1.browser.native.v2",
        "handler_revision":"variant1.browser.native-handler.v2",
        "methods":[{"name":"read"},{"name":"navigate"},{"name":"screenshot"},{"name":"tabs"}]});
    let mut legacy_schema = current.clone();
    legacy_schema["schema_revision"] = json!("variant1.browser.native.v1");
    let mut legacy_handler = current.clone();
    legacy_handler["handler_revision"] = json!("variant1.browser.native-handler.v1");
    let mut no_read = current.clone();
    no_read["methods"] = json!([{"name":"tabs"}]);
    let mut remapped = current.clone();
    remapped["methods"][0]["operation"] = json!("list_tabs");
    for (i, desc) in [legacy_schema, legacy_handler, no_read, remapped]
        .into_iter()
        .enumerate()
    {
        let catalog = Catalog::open(dir.path(), vec![desc])?;
        let chat = format!("older-browser-{i}");
        let discovery = catalog.runtime_prompt_projection(&chat, 1, query, false)?;
        let receipt = catalog.select(&chat, "explore")?;
        for text in [&discovery["turn"], &receipt["mount_card"]] {
            let text = text.as_str().unwrap();
            assert!(
                !text.contains("result.elements") && !text.contains("element.click()"),
                "{text}"
            );
        }
    }
    let catalog = Catalog::open(dir.path(), vec![current])?;
    let other = catalog.runtime_prompt_projection("v2", 1, "search source code", false)?;
    assert!(!other["turn"].as_str().unwrap().contains("result.elements"));
    let discovery = catalog.runtime_prompt_projection("v2", 1, query, false)?;
    let receipt = catalog.select("v2", "explore")?;
    let selected = catalog.runtime_prompt_projection("v2", 1, query, false)?;
    for text in [
        &discovery["turn"],
        &receipt["mount_card"],
        &selected["turn"],
    ] {
        let text = text.as_str().unwrap();
        assert_eq!(text.matches("result.elements").count(), 1, "{text}");
        for fragment in [
            "browser.read(tab_id=",
            "element.metadata",
            "document_epoch",
            "actions",
            "element.fill(text)",
            "element.click()",
            "element.keys('Enter')",
            "before submitting",
            "outcome is uncertain",
        ] {
            assert!(text.contains(fragment), "{text}");
        }
        assert!(!text.contains("browser.click(") && !text.contains("browser.fill("));
    }
    Ok(())
}
