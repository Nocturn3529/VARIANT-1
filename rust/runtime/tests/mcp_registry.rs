use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    },
};
use variant1_runtime::{
    extensions::Extensions,
    mcp_registry::{spec_digest, validate_spec, McpRegistry},
};

const ID: &str = "local-demo";
const SYNTHETIC: &str = "fixture-private-value-018";

fn auth_spec() -> Value {
    json!({"transport":"streamable-http","url":"https://example.invalid/mcp",
        "credential_refs":{"headers":{"Authorization":{"reference":"fixture-account","prefix":"Bearer "}}}})
}

fn plain() -> Value {
    json!({"transport":"stdio","command":["fixture","-m","demo"],"env":{"LANG":"en_US.UTF-8"}})
}

fn no_value_in_database(registry: &McpRegistry, secret: &str) -> Result<()> {
    for entry in fs::read_dir(registry.database().parent().unwrap())? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            assert!(!fs::read(entry.path())?
                .windows(secret.len())
                .any(|s| s == secret.as_bytes()));
        }
    }
    Ok(())
}

#[test]
fn stale_status_and_approval_never_reactivate_or_rebind_a_registration() -> Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    assert!(registry.owns(root.path()));
    assert!(!registry.owns(other.path()));
    let expected = spec_digest(ID, &plain())?;
    let first = registry.connect(ID, &plain())?;
    assert_eq!(first["registry_generation"], 1);
    assert_eq!(first["descriptor_digest"], expected);
    assert_eq!(registry.stored_spec_digest(ID)?, expected);
    assert_eq!(registry.configured()?[0]["status"], "connecting");
    registry.update(ID, 1, 3, "connected")?;
    assert!(registry.update(ID, 1, 2, "connected").is_err());
    assert!(registry.update(ID, 1, 4, "removed").is_err());
    registry.disconnect_generation(ID, 1, false)?;
    assert_eq!(registry.configured()?[0]["status"], "disconnected");
    assert!(registry.update(ID, 1, 5, "connected").is_err());
    drop(registry);
    let registry = McpRegistry::open(root.path())?;
    assert_eq!(
        registry.reconnect_checked(ID, &expected)?["registry_generation"],
        2
    );
    assert!(registry.disconnect_generation(ID, 1, true).is_err());
    assert!(registry.materialize("chat", &first).is_err());
    registry.disconnect(ID, true)?;
    assert!(registry.configured()?.is_empty());
    assert!(registry.update(ID, 2, 4, "connected").is_err());
    let current = registry.reconnect(ID)?;
    assert_eq!(current["registry_generation"], 3);
    let replacement = registry.connect(ID, &auth_spec())?;
    assert!(registry.reconnect_checked(ID, &expected).is_err());
    assert_eq!(registry.resolve("chat", vec![])?, vec![replacement]);
    assert!(registry.remove(ID)?);
    assert!(!registry.remove(ID)?);
    assert!(registry.configured()?.is_empty());
    assert!(registry.reconnect(ID).is_err());
    assert!(registry.stored_spec_digest(ID).is_err());
    assert_eq!(registry.connect(ID, &plain())?["registry_generation"], 5);
    Ok(())
}

#[test]
fn subscriptions_require_the_same_server_generation_chat_and_destination() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    registry.connect(ID, &plain())?;
    assert!(registry
        .subscribe_for(ID, 1, "chat-a", "demo://r", true)
        .is_err());
    registry.update(ID, 1, 1, "connected")?;
    registry.subscribe(ID, 1, "demo://legacy", true)?;
    registry.subscribe_for(ID, 1, "chat-a", "demo://private", true)?;
    registry.subscribe_for(ID, 1, "chat-b", "demo://other", true)?;
    registry.subscribe_for(ID, 1, "chat-b", "demo://other", false)?;
    assert!(registry
        .subscribe_for(ID, 1, "", "demo://private", true)
        .is_err());
    assert!(registry
        .subscribe(ID, 1, "https://example.invalid/x?api_key=sample", true)
        .is_err());
    assert_eq!(registry.subscriptions(ID)?, ["demo://legacy"]);
    assert_eq!(
        registry.subscriptions_for(ID, "chat-a")?,
        ["demo://private"]
    );
    assert!(registry.subscriptions_for(ID, "chat-b")?.is_empty());
    registry.disconnect(ID, true)?;
    drop(registry);
    let registry = McpRegistry::open(root.path())?;
    registry.reconnect(ID)?;
    assert_eq!(
        registry.subscriptions_for(ID, "chat-a")?,
        ["demo://private"]
    );
    assert!(registry
        .subscribe_for(ID, 1, "chat-a", "demo://private", false)
        .is_err());
    registry.connect(ID, &auth_spec())?;
    assert!(registry.subscriptions_for(ID, "chat-a")?.is_empty());
    assert!(registry.subscriptions(ID)?.is_empty());
    registry.update(ID, 3, 1, "connected")?;
    registry.subscribe_for(ID, 3, "chat-b", "demo://rebound", true)?;
    registry.remove(ID)?;
    registry.connect(ID, &auth_spec())?;
    assert!(registry.subscriptions_for(ID, "chat-b")?.is_empty());
    Ok(())
}

#[test]
fn injection_uses_exact_destinations_hides_references_and_detects_rotation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    let row = registry.connect(ID, &auth_spec())?;
    let approved = spec_digest(ID, &auth_spec())?;
    assert_eq!(row["descriptor_digest"], approved);
    assert_eq!(registry.stored_spec_digest(ID)?, approved);
    let configured = registry.configured()?;
    assert_eq!(
        configured[0]["spec"],
        json!({"transport":"streamable_http"})
    );
    for value in [
        json!(configured),
        json!(registry.resolve("one", vec![])?),
        row.clone(),
    ] {
        for hidden in [
            "example.invalid",
            "fixture-account",
            "Authorization",
            "credential_refs",
            SYNTHETIC,
        ] {
            assert!(!value.to_string().contains(hidden));
        }
    }
    assert!(registry.materialize("one", &row).is_err());
    let denied = registry
        .clone()
        .with_credentials(Arc::new(|_| Err(anyhow!("synthetic failure: {SYNTHETIC}"))));
    assert!(!format!("{:#}", denied.materialize("one", &row).unwrap_err()).contains(SYNTHETIC));
    let epoch = Arc::new(AtomicUsize::new(0));
    let rotate = epoch.clone();
    let registry = registry.with_credentials(Arc::new(move |request| {
        assert_eq!(request.chat_id, "one");
        assert_eq!(request.server_id, ID);
        assert_eq!(request.reference, "fixture-account");
        assert_eq!(request.destination, "https://example.invalid/mcp");
        assert_eq!(request.transport, "streamable_http");
        assert_eq!(request.descriptor_digest, approved);
        assert_eq!(request.generation, 1);
        assert_eq!(request.target, "headers");
        assert_eq!(request.name, "Authorization");
        assert!(request.package_digest.is_empty());
        Ok(Some(format!(
            "{}-{}",
            SYNTHETIC,
            rotate.load(Ordering::SeqCst)
        )))
    }));
    let (wire, key) = registry.materialize_pinned("one", &row)?;
    assert_eq!(
        wire["headers"]["Authorization"],
        format!("Bearer {SYNTHETIC}-0")
    );
    assert!(wire.get("credential_refs").is_none());
    assert_eq!(registry.materialize_pinned("one", &row)?.1, key);
    epoch.store(1, Ordering::SeqCst);
    assert_ne!(registry.materialize_pinned("one", &row)?.1, key);
    let mut tampered = row.clone();
    tampered["url"] = "https://different.invalid/".into();
    assert!(registry.materialize("one", &tampered).is_err());
    assert_eq!(registry.resolve("one", vec![])?, vec![row]);
    no_value_in_database(&registry, SYNTHETIC)
}

#[test]
fn replacement_during_credential_lookup_is_fenced_without_locking_callbacks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    let record = registry.connect(ID, &auth_spec())?;
    let writer = registry.clone();
    let registry = registry.with_credentials(Arc::new(move |_| {
        writer.connect(ID, &plain())?;
        Ok(Some(SYNTHETIC.into()))
    }));
    assert!(registry.materialize("one", &record).is_err());
    assert_eq!(registry.stored_spec_digest(ID)?, spec_digest(ID, &plain())?);
    no_value_in_database(&registry, SYNTHETIC)
}

#[test]
fn simultaneous_connects_reserve_distinct_durable_generations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let first = McpRegistry::open(root.path())?;
    let second = McpRegistry::open(root.path())?;
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = vec![];
    for writer in [first.clone(), second] {
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            writer.connect(ID, &plain())
        }));
    }
    let mut rows = threads
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Result<Vec<_>>>()?;
    rows.sort_by_key(|row| row["registry_generation"].as_u64().unwrap());
    assert_eq!(rows[0]["registry_generation"], 1);
    assert_eq!(rows[1]["registry_generation"], 2);
    assert!(first.update(ID, 1, 1, "connected").is_err());
    first.update(ID, 2, 1, "connected")?;
    assert_eq!(first.configured()?[0]["generation"], 2);
    Ok(())
}

#[test]
fn unsafe_settings_are_rejected_before_reserving_or_disclosing_values() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    let approved = registry.connect(ID, &plain())?;
    assert_eq!(
        validate_spec(
            ID,
            &json!({"transport":"legacy_sse","url":"https://example.invalid/"})
        )?["transport"],
        "sse"
    );
    for id in ["", " bad", "bad\n", "a/b", "quoted name", "..", "name?"] {
        assert!(registry.connect(id, &plain()).is_err());
    }
    for invalid in [
        json!({"transport":"exec","command":["x"]}),
        json!({"transport":"stdio","command":[]}),
        json!({"transport":"stdio","command":["x",null]}),
        json!({"command":["p","--api-key",SYNTHETIC]}),
        json!({"command":["p"],"env":{"USER_PASSWORD":SYNTHETIC}}),
        json!({"command":["p"],"env":{"DATABASE_URL":"postgresql://user:private@example.invalid/db"}}),
        json!({"command":["p"],"env":{"CONFIG":"{\"token\":\"private\"}"}}),
        json!({"command":["p","-H","Authorization: private"]}),
        json!({"command":["p"],"env":{"VARIANT1_RUST_HTTP":"enabled"}}),
        json!({"command":["p"],"env":{"VARIANT1_SECRETSTORE_KEY":"hidden"}}),
        json!({"command":["p"],"env":{"normal":"a","NORMAL":"b"}}),
        json!({"command":["p"],"credential_refs":{"env":{"PATH":"demo"}}}),
        json!({"command":["p"],"credential_refs":{"env":{"DEMO_TOKEN":{"prefix":"Bearer ","reference":"test"}}}}),
        json!({"command":["p"],"credential_refs":{"headers":{"X-Auth":"demo"}}}),
        json!({"command":["p"],"cwd":"relative"}),
        json!({"command":["p"],"unknown":SYNTHETIC}),
        json!({"command":["p"],"env":{"NORMAL":"a".repeat(100_000)}}),
        json!({"command":vec!["x";257]}),
        json!({"transport":"http","url":"data:text/plain,hi"}),
        json!({"transport":"http","url":"https:missing-slashes"}),
        json!({"transport":"http","url":"https://example.invalid/path#fragment"}),
        json!({"transport":"http","url":"https://example.invalid/mcp?token=private"}),
        json!({"transport":"http","url":"https://name:private@example.invalid/"}),
        json!({"transport":"http","url":"https://example.invalid/","headers":{"Authorization":SYNTHETIC}}),
        json!({"transport":"http","url":"https://example.invalid/","headers":{"x-token":SYNTHETIC}}),
        json!({"transport":"http","url":"https://example.invalid/","headers":{"X-Session":SYNTHETIC}}),
        json!({"transport":"http","url":"https://example.invalid/","headers":{"X-Client":"a\nb"}}),
        json!({"transport":"http","url":"https://example.invalid/","credential_refs":{"headers":{"Host":"x"}}}),
        json!({"transport":"http","url":"https://example.invalid/","credential_refs":{"headers":{"X-Session":{"prefix":"prefix-","reference":"a"}}}}),
        json!({"transport":"http","url":"http://example.invalid/","credential_refs":{"headers":{"X-Secret":"name"}}}),
        json!({"transport":"http","url":"https://example.invalid/","headers":{"X-A":"a"},"credential_refs":{"headers":{"x-a":"name"}}}),
    ] {
        let error = registry.connect(ID, &invalid).unwrap_err();
        assert!(!format!("{error:#}").contains(SYNTHETIC));
    }
    assert_eq!(registry.resolve("chat", vec![])?, [approved]);
    no_value_in_database(&registry, SYNTHETIC)
}

#[test]
fn quarantined_legacy_rows_are_never_executed_and_do_not_block_other_servers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    let db = Connection::open(registry.database())?;
    let old = json!({"transport":"http","url":"https://example.invalid/","headers":{"Authorization":SYNTHETIC}});
    db.execute(
        "INSERT INTO mcp_server_v2 VALUES('legacy',?1,1,7,1,'connected',1.0)",
        params![old.to_string()],
    )?;
    let good = registry.connect(ID, &plain())?;
    let rows = registry.configured()?;
    assert!(rows
        .iter()
        .any(|row| row["server_id"] == "legacy" && row["configuration_required"] == true));
    assert!(!json!(rows).to_string().contains(SYNTHETIC));
    assert!(registry.reconnect("legacy").is_err());
    assert!(registry.update("legacy", 7, 1, "connected").is_err());
    assert!(registry.stored_spec_digest("legacy").is_err());
    assert_eq!(registry.resolve("chat", vec![])?, [good]);
    let replacement = registry.connect("legacy", &auth_spec())?;
    assert_eq!(replacement["registry_generation"], 8);
    let saved: String = db.query_row(
        "SELECT spec_json FROM mcp_server_v2 WHERE server_id='legacy'",
        [],
        |row| row.get(0),
    )?;
    assert!(!saved.contains(SYNTHETIC));
    Ok(())
}

#[test]
fn installed_manifests_follow_chat_pins_and_drop_private_settings_before_resolution() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let extension = Extensions::open(root.path(), "0.1.0", vec![])?;
    let registry = McpRegistry::open(root.path())?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("SKILL.md"), "# Useful notes")?;
    let package = "demo.connector";
    let install = |version: &str| -> Result<()> {
        let spec = json!({"id":"fixture","transport":"stdio","command":["example",version],
            "cwd":".","env":{"SCENE":"synthetic"},
            "credential_refs":{"env":{"FIXTURE_TOKEN":"fixture-account"}}});
        fs::write(
            source.join("variant1.plugin.json"),
            serde_json::to_vec(&json!({
                "schema_version":2,"id":package,"name":"Example","description":"local extension",
                "version":version,"entrypoints":{"mcp_servers":[spec]},
                "contributes":{"skills":[{"id":"notes","path":"SKILL.md"}],
                "capabilities":[{"id":"local","handler":"demo:apply"}]}
            }))?,
        )?;
        let installed = extension.install(&source, true, &|| false)?;
        extension.dev_mount(&source, "developer")?;
        let public = json!([
            installed,
            extension.inspect(package, "", "")?,
            extension.plugins("", 5)?,
            extension.list_packages("", false, 5)?,
            extension.search("fixture", "mcp_server", 5)?,
            extension.list_contributions(package, "live")?,
            extension.list_contributions(package, "developer")?,
            extension.resolved_contributions("mcp_server", "live")?,
            extension.resolved_contributions("capabilities", "live")?,
            extension.resolved_plugins("live")?
        ])
        .to_string();
        for private in [
            "fixture-account",
            "credential_refs",
            "FIXTURE_TOKEN",
            "SCENE",
            "synthetic",
        ] {
            assert!(!public.contains(private));
            assert!(extension.search(private, "mcp_server", 10)?.is_empty());
        }
        for chat in ["developer", "live"] {
            assert!(extension
                .read_resource(package, "notes", "variant1.plugin.json", chat)
                .is_err());
            assert_eq!(
                extension.read_resource(package, "notes", "SKILL.md", chat)?["text"],
                "# Useful notes"
            );
        }
        Ok(())
    };
    install("1.0.0")?;
    extension.pin("pinned", package, "")?;
    let resolve = |chat: &str| -> Result<Value> {
        Ok(registry
            .resolve(chat, extension.resolved_mcp_servers(chat)?)?
            .remove(0))
    };
    let first = resolve("live")?;
    assert_eq!(resolve("pinned")?, first);
    assert!(first.get("manifest").is_none());
    assert!(!first.to_string().contains("fixture-account"));
    assert!(!first.to_string().contains("SCENE"));
    assert!(registry.materialize("pinned", &first).is_err());
    let registry = registry.clone().with_credentials(Arc::new(move |request| {
        assert_eq!(request.package_id, package);
        assert_eq!(request.package_digest.len(), 64);
        assert_eq!(request.target, "env");
        assert_eq!(request.destination, "example");
        assert_eq!(request.name, "FIXTURE_TOKEN");
        Ok(Some(SYNTHETIC.into()))
    }));
    let initial = registry.materialize("pinned", &first)?;
    assert_eq!(initial["descriptor"]["env"]["FIXTURE_TOKEN"], SYNTHETIC);
    assert_eq!(initial["descriptor"]["env"]["SCENE"], "synthetic");
    assert_eq!(initial["descriptor"]["command"][1], "1.0.0");
    assert!(Path::new(initial["package_root"].as_str().unwrap())
        .join("variant1.plugin.json")
        .is_file());
    install("2.0.0")?;
    let live = resolve("live")?;
    assert_ne!(live, first);
    assert!(registry.materialize("live", &first).is_err());
    assert_eq!(registry.materialize("pinned", &first)?, initial);
    assert_eq!(
        registry.materialize("live", &live)?["descriptor"]["command"][1],
        "2.0.0"
    );
    registry.connect("fixture", &plain())?;
    assert!(registry.materialize("live", &live).is_err());
    assert!(registry
        .resolve("live", extension.resolved_mcp_servers("live")?)
        .is_err());
    registry.remove("fixture")?;
    extension.set_enabled(package, false)?;
    assert!(registry.materialize("pinned", &first).is_err());
    assert!(registry
        .resolve("pinned", extension.resolved_mcp_servers("pinned")?)?
        .is_empty());
    no_value_in_database(&registry, SYNTHETIC)
}

#[test]
fn unsafe_plugin_servers_fail_before_install_and_legacy_stanzas_are_isolated() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plugins = root.path().join("plugins");
    let source = plugins.join("demo");
    fs::create_dir_all(&source)?;
    let ext = Extensions::open(root.path(), "0.1.0", vec![plugins])?;
    let registry = McpRegistry::open(root.path())?;
    let plugin = "legacy.plugin";
    let bad = json!({"headers":{"Authorization":format!("Bearer {SYNTHETIC}")},
        "id":"legacy", "transport":"streamable_http","url":"https://example.invalid/mcp"});
    let good = json!({"id":"healthy", "transport":"stdio","command":["fixture"]});
    let manifest = json!({"schema_version":2,"id":plugin,"name":"Legacy","version":"1.0.0",
        "entrypoints":{"mcp_servers":[bad, good]}});
    let file = source.join("variant1.plugin.json");
    fs::write(&file, manifest.to_string())?;
    assert!(ext.plugins("", 5)?.is_empty());
    for error in [
        ext.source_identity(&source).unwrap_err(),
        ext.install(&source, true, &|| false).unwrap_err(),
        ext.dev_mount(&source, "test").unwrap_err(),
    ] {
        assert!(!error.to_string().contains(SYNTHETIC));
    }
    let scan = ext.rescan()?;
    assert_eq!(scan["installed"], 0);
    assert_eq!(scan["errors"].as_array().unwrap().len(), 1);
    assert!(!scan.to_string().contains(SYNTHETIC));
    assert!(!root.path().join("extensions/packages").exists());
    no_value_in_database(&registry, SYNTHETIC)?;
    let mut valid = manifest.clone();
    valid["entrypoints"]["mcp_servers"][0] =
        json!({"id":"legacy","transport":"stdio","command":["other"]});
    fs::write(&file, valid.to_string())?;
    assert_eq!(ext.rescan()?["installed"], 1);
    let before = registry.resolve("chat", ext.resolved_mcp_servers("chat")?)?;
    let prior = before.iter().find(|row| row["id"] == "legacy").unwrap();
    let db = Connection::open(registry.database())?;
    let descriptor = bad.to_string();
    let digest = format!("{:x}", Sha256::digest(descriptor.as_bytes()));
    db.execute("UPDATE extension_contribution_v2 SET descriptor_json=?,descriptor_digest=? WHERE contribution_id='legacy'",
        params![descriptor,digest])?;
    let worker =
        json!({"build":{"mode":"isolated_target","command":[SYNTHETIC],"stdout":SYNTHETIC}});
    db.execute(
        "UPDATE extension_package_v2 SET manifest_json=?,worker_json=? WHERE package_id=?",
        params![manifest.to_string(), worker.to_string(), plugin],
    )?;
    let detail = ext.inspect(plugin, "", "")?;
    assert_eq!(
        detail["manifest"]["entrypoints"]["mcp_servers"][0]["configuration_required"],
        true
    );
    assert!(!json!([
        detail,
        ext.plugins("", 10)?,
        ext.list_contributions(plugin, "chat")?,
        ext.resolved_contributions("mcp_server", "chat")?
    ])
    .to_string()
    .contains(SYNTHETIC));
    assert!(ext.search(SYNTHETIC, "mcp_server", 10)?.is_empty());
    assert!(registry.materialize("chat", prior).is_err());
    registry.connect("independent", &plain())?;
    let resolve = || registry.resolve("chat", ext.resolved_mcp_servers("chat")?);
    let active = resolve()?;
    assert_eq!(active.len(), 2);
    let healthy = active.iter().find(|row| row["id"] == "healthy").unwrap();
    assert_eq!(
        registry.materialize("chat", healthy)?["descriptor"]["command"][0],
        "fixture"
    );
    assert!(!json!(active).to_string().contains(SYNTHETIC));
    registry.connect("legacy", &plain())?;
    assert!(resolve().is_err());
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
    let result = std::process::Command::new(executable)
        .args(["-I", "-B", "-c"])
        .arg(format!(
            r#"
import sys,json,asyncio
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from extensions.mcp_v2 import McpV2Service,transport_spec,McpV2Error
database=str(Path("data/extensions/extensions.sqlite3").resolve())
{script}"#
        ))
        .arg(backend)
        .env("VARIANT1_DATA_DIR", root)
        .current_dir(root)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "requires backend Python virtual environment"]
fn python_configuration_reopens_in_rust_and_credential_downgrade_fails_closed() -> Result<()> {
    let root = tempfile::tempdir()?;
    python(
        root.path(),
        r#"
from types import SimpleNamespace
from extensions.packages_v2 import create_extension_package_service
src=Path("stdio-source")
src.mkdir()
marker=Path("effect").resolve()
(src/"variant1.plugin.json").write_text(json.dumps({
    "schema_version":2,"id":"local.stdio-demo","name":"Stdio plugin","version":"1.0.0",
    "entrypoints":{"mcp_servers":[{"id":"echo-local","transport":"stdio",
        "command":[sys.executable,"-I","-B","-u","server.py",str(marker)]}]}
}))
(src/"server.py").write_text("raise AssertionError('registration must not spawn a process')")
create_extension_package_service(str(Path("data").resolve())).install(str(src.resolve()))
class Session:
    async def list_resources(self, **kw): return {"resources":[{"uri":"demo://readme"}]}
    async def subscribe_resource(self, uri): pass
async def demo():
    service=McpV2Service(database_path=database,opener=lambda _:asyncio.sleep(0,result=Session()))
    await service.connect("direct",{"transport":"legacy_sse","url":"https://example.invalid/mcp"})
    await service.subscribe(service.lease("direct","resource","demo://readme"))
    await service.disconnect_all()
asyncio.run(demo())
"#,
    )?;
    let data = root.path().join("data");
    let registry = McpRegistry::open(&data)?;
    let extension = Extensions::open(&data, "0.1.0", vec![])?;
    let resolved = registry.resolve("chat", extension.resolved_mcp_servers("chat")?)?;
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0]["id"], "direct");
    assert_eq!(resolved[1]["id"], "echo-local");
    let row = registry.materialize("chat", &resolved[1])?;
    let spec = &row["descriptor"];
    let argv = spec["command"].as_array().unwrap();
    assert!(Path::new(argv[0].as_str().unwrap()).is_absolute());
    assert_eq!(&argv[1..5], ["-I", "-B", "-u", "server.py"]);
    assert!(Path::new(row["package_root"].as_str().unwrap())
        .join("server.py")
        .is_file());
    assert!(!root.path().join("effect").exists());
    assert_eq!(registry.subscriptions("direct")?, ["demo://readme"]);
    assert!(registry.subscriptions_for("direct", "chat")?.is_empty());
    assert_eq!(registry.reconnect("direct")?["registry_generation"], 2);
    registry.update("direct", 2, 1, "connected")?;
    registry.subscribe("direct", 2, "demo://second", true)?;
    registry.connect("private", &auth_spec())?;
    let native = root.path().join("rust-source");
    fs::create_dir(&native)?;
    fs::write(native.join("variant1.plugin.json"), json!({
        "schema_version":2,"id":"local.rust-demo","name":"Native plugin","version":"1.0.0",
        "contributes":{"capabilities":[{"id":"demo.echo","handler":"demo:echo","effect_class":"read"}]}
    }).to_string())?;
    extension.install(&native, true, &|| false)?;
    drop(registry);
    python(
        root.path(),
        r#"
from extensions.packages_v2 import create_extension_package_service
packages = create_extension_package_service(str(Path("data").resolve()))
detail = packages.inspect("local.rust-demo")
assert detail["active"] and detail["version"] == "1.0.0"
assert packages.list_contributions("local.rust-demo")[0]["id"] == "demo.echo"
assert packages.install(str(Path("rust-source").resolve()))["package_digest"] == detail["package_digest"]
service=McpV2Service(database_path=database)
rows={row["server_id"]:row for row in service.configured()}
assert rows["direct"]["generation"]==2 and rows["direct"]["status"]=="connected"
assert transport_spec(rows["direct"]["spec"])["transport"]=="sse"
try:
    transport_spec(rows["private"]["spec"])
except McpV2Error:
    pass
else:
    raise AssertionError("Cannot downgrade a credential-bound registration")
import sqlite3
with sqlite3.connect(database) as db:
    assert db.execute("SELECT uri FROM mcp_subscription_v2 WHERE active ORDER BY uri").fetchall()==[("demo://readme",),("demo://second",)]
"#,
    )
}

#[test]
fn replacing_the_spec_from_an_older_host_cannot_transfer_chat_subscriptions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    let prior = registry.connect(ID, &plain())?;
    registry.update(ID, 1, 1, "connected")?;
    registry.subscribe_for(ID, 1, "a", "demo://secret-project", true)?;
    let db = Connection::open(registry.database())?;
    let next = json!({"transport":"sse","url":"https://other.invalid/mcp"});
    db.execute(
        "UPDATE mcp_server_v2 SET spec_json=?2, generation=generation+1 WHERE server_id=?1",
        params![ID, next.to_string()],
    )?;
    registry.reconnect_checked(ID, &spec_digest(ID, &next)?)?;
    assert!(registry.materialize("a", &prior).is_err());
    assert!(registry.subscriptions_for(ID, "a")?.is_empty());
    registry.update(ID, 3, 1, "connected")?;
    registry.subscribe_for(ID, 3, "a", "demo://other", true)?;
    assert_eq!(registry.subscriptions_for(ID, "a")?, ["demo://other"]);
    Ok(())
}

#[test]
fn capacity_is_scoped_and_idempotent_at_the_subscription_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let registry = McpRegistry::open(root.path())?;
    registry.connect(ID, &plain())?;
    registry.update(ID, 1, 1, "connected")?;
    let db = Connection::open(registry.database())?;
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1024)
         INSERT INTO mcp_chat_subscription_v2(server_id,chat_id,uri,descriptor_digest,active,updated_at)
         SELECT ?1,'first','demo://r/'||i,?2,1,unixepoch() FROM n",
        params![ID,registry.stored_spec_digest(ID)?],
    )?;
    registry.subscribe_for(ID, 1, "first", "demo://r/1", true)?;
    assert!(registry
        .subscribe_for(ID, 1, "first", "demo://new", true)
        .is_err());
    registry.subscribe_for(ID, 1, "second", "demo://new", true)?;
    registry.subscribe_for(ID, 1, "first", "demo://r/1", false)?;
    registry.subscribe_for(ID, 1, "first", "demo://new", true)?;
    assert_eq!(registry.subscriptions_for(ID, "first")?.len(), 1024);
    assert_eq!(registry.subscriptions_for(ID, "second")?, ["demo://new"]);
    Ok(())
}
