use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use variant1_runtime::broker::is_unknown_effect;
use variant1_runtime::extensions::Extensions;

#[path = "extensions/legacy.rs"]
mod legacy;

const ID: &str = "com.example.demo";
const MANIFEST: &str = "variant1.plugin.json";

fn package(path: &Path, version: &str) -> Result<Value> {
    fs::create_dir_all(path.join("skills/demo"))?;
    fs::create_dir_all(path.join("schemas"))?;
    fs::write(
        path.join("skills/demo/SKILL.md"),
        format!("---\nname: Demo\ndescription: Example skill\n---\n# Demo {version}\n"),
    )?;
    fs::write(path.join("skills/demo/sample.bin"), [255, 0])?;
    fs::write(path.join("schemas/echo.json"), r#"{"type":"object"}"#)?;
    let manifest = json!({
        "schema_version":2,"id":ID,"version":version,"name":"Demo","description":"Example plugin",
        "compatibility":{"variant1":">=0.1.0 <0.2"},
        "entrypoints":{"mcp_servers":[{"id":"demo-mcp","transport":"stdio","command":["python","-m","demo.mcp"]}]},
        "contributes":{
            "skills":[{"id":"demo","path":"skills/demo/SKILL.md"}],
            "capabilities":[{"id":"demo.echo","handler":"demo:echo","input_schema":"schemas/echo.json","effect_class":"read"}]
        },
        "permissions":["files.read"]
    });
    fs::write(path.join(MANIFEST), manifest.to_string())?;
    Ok(manifest)
}

#[test]
fn active_and_pinned_resolution_rollback_and_deactivation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    package(&source, "1.0.0")?;
    let first = service.install(&source, true, &|| false)?;
    assert_eq!(first["active"], true);
    assert_eq!(first["contributions"].as_array().unwrap().len(), 3);
    assert_eq!(service.install(&source, true, &|| false)?, first);
    assert!(service.update(&source, &|| false).is_err());
    service.pin("pinned", ID, "")?;
    let mut manifest = package(&source, "2.0.0")?;
    let capability = &mut manifest["contributes"]["capabilities"][0];
    capability["id"] = "demo.echo2".into();
    capability["name"] = "Reverb".into();
    capability["description"] = "Acoustic reflection".into();
    fs::write(source.join(MANIFEST), manifest.to_string())?;
    let second = service.update(&source, &|| false)?;
    assert_ne!(first["catalog_revision"], second["catalog_revision"]);
    for (chat, expected) in [("pinned", &first), ("other", &second)] {
        let servers = service.resolved_mcp_servers(chat)?;
        assert_eq!(servers[0]["package_root"], expected["source_path"]);
        assert_eq!(servers[0]["descriptor"]["command"][0], "python");
        let plugins = service.resolved_plugins(chat)?;
        assert_eq!(plugins[0]["package_digest"], expected["package_digest"]);
        assert_eq!(plugins[0]["contribution_count"], 1);
        let searchable = plugins[0]["capability_search"].as_str().unwrap();
        assert!(searchable.contains("demo.echo"));
        for text in ["demo.echo2", "Reverb", "Acoustic reflection"] {
            assert_eq!(searchable.contains(text), chat == "other");
        }
        let skill = service.read_resource(ID, "demo", "SKILL.md", chat)?;
        assert!(skill["text"]
            .as_str()
            .unwrap()
            .contains(expected["version"].as_str().unwrap()));
        let binary = service.read_resource(ID, "demo", "sample.bin", chat)?;
        assert!(binary["text"].is_null());
        assert_eq!(binary["binary"], true);
    }
    assert_eq!(
        service.search("echo", "capabilities", 10)?[0]["version"],
        "2.0.0"
    );
    assert_eq!(service.rollback(ID, "", &|| false)?, first);
    assert_eq!(service.list_packages("", false, 10)?[0]["active"], false);
    assert_eq!(service.list_packages("", true, 10)?[0]["active"], true);
    service.deactivate(ID, true)?;
    assert!(service.resolved_plugins("another")?.is_empty());
    assert_eq!(service.resolved_plugins("pinned")?.len(), 1);
    service.set_enabled(ID, false)?;
    assert!(service.resolved_plugins("pinned")?.is_empty());
    assert_eq!(service.set_enabled(ID, true)?["detail"]["version"], "2.0.0");
    Ok(())
}

#[test]
fn a_later_disable_wins_over_staging_and_existing_package_activation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    package(&source, "1.0.0")?;
    service.install(&source, true, &|| false)?;
    let revision = service.review_installed()?.activation_revision();
    let staged = service.at_reviewed_revision(&revision)?;
    let existing = service.at_reviewed_revision(&revision)?;
    package(&source, "2.0.0")?;
    let identity = service.source_identity(&source)?;
    let disabled = std::cell::Cell::new(false);
    let disable_during_copy = || {
        if !disabled.get()
            && fs::read_dir(tmp.path().join("extensions"))
                .unwrap()
                .any(|item| {
                    item.unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("extension-")
                })
        {
            service.deactivate(ID, false).unwrap();
            disabled.set(true);
        }
        false
    };
    let failure = staged
        .install_checked(
            &source,
            true,
            &disable_during_copy,
            identity["package_digest"].as_str(),
            true,
        )
        .unwrap_err();
    assert!(disabled.get());
    assert_eq!(failure.to_string(), "plugin catalog changed");
    assert!(service.inspect(ID, "2.0.0", "").is_err());
    package(&source, "1.0.0")?;
    assert!(existing.install(&source, true, &|| false).is_err());
    assert_eq!(service.inspect(ID, "1.0.0", "")?["active"], false);
    let reopened = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    assert!(reopened.at_reviewed_revision(&revision).is_err());
    assert!(reopened.resolved_plugins("other")?.is_empty());
    Ok(())
}

#[test]
fn reviewed_rescan_advances_only_across_its_own_installs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let plugins = tmp.path().join("plugins");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![plugins.clone()])?;
    package(&plugins.join("first"), "1.0.0")?;
    let second = plugins.join("second");
    let mut manifest = package(&second, "1.0.0")?;
    manifest["id"] = "com.example.second".into();
    manifest["entrypoints"]["mcp_servers"][0]["id"] = "second-mcp".into();
    manifest["contributes"]["skills"][0]["id"] = "second".into();
    manifest["contributes"]["capabilities"][0]["id"] = "second.echo".into();
    fs::write(second.join(MANIFEST), manifest.to_string())?;
    let reviewed =
        service.at_reviewed_revision(&service.review_installed()?.activation_revision())?;
    let plan = service.review_sources(&|| false)?.rescan_plan();
    assert_eq!(reviewed.rescan_reviewed(&plan, &|| false)?["installed"], 2);
    assert_eq!(service.list_packages("", true, 10)?.len(), 2);
    service.deactivate(ID, false)?;
    assert!(reviewed
        .install(plugins.join("first"), true, &|| false)
        .is_err());
    assert_eq!(service.inspect(ID, "1.0.0", "")?["active"], false);
    Ok(())
}

#[test]
fn rescans_isolate_bad_sources_and_remember_disablement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let plugins = tmp.path().join("plugins");
    let source = plugins.join("demo");
    let bad = plugins.join("broken");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![plugins.clone(), plugins])?;
    package(&source, "1.0.0")?;
    fs::create_dir(&bad)?;
    fs::write(bad.join(MANIFEST), "{")?;
    let scan = service.rescan()?;
    assert_eq!(scan["installed"], 1);
    assert_eq!(scan["discovered"], 2);
    assert_eq!(scan["errors"].as_array().unwrap().len(), 1);
    assert_eq!(service.plugins("broken", 10)?[0]["status"], "error");
    assert_eq!(service.rescan()?["unchanged"], 1);
    service.set_enabled(ID, false)?;
    package(&source, "1.1.0")?;
    assert_eq!(service.rescan()?["updated"], 1);
    let list = service.plugins("demo", 10)?;
    assert_eq!(list[0]["version"], "1.1.0");
    assert_eq!(list[0]["active"], false);
    assert_eq!(
        list[0]["contribution_kinds"],
        json!(["capabilities", "mcp_server", "skills"])
    );
    assert!(service.resolved_plugins("other")?.is_empty());
    fs::write(source.join("extra"), "mutation")?;
    assert_eq!(service.rescan()?["errors"].as_array().unwrap().len(), 2);
    assert!(service.install(&source, true, &|| false).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn long_profile_preserves_staged_extension_files_and_publication_marker() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join("profile-".repeat(19));
    let source = tmp.path().join("demo");
    package(&source, "1.0.0")?;
    let service = Extensions::open(&profile, "0.1.0", vec![])?;
    let installed = service.install(&source, true, &|| false)?;
    let path = Path::new(installed["source_path"].as_str().unwrap());
    assert!(path.join(MANIFEST).as_os_str().len() > 260);
    assert!(path
        .parent()
        .unwrap()
        .join(".variant1-publication")
        .is_file());
    assert_eq!(
        fs::read(path.join(MANIFEST))?,
        fs::read(source.join(MANIFEST))?
    );
    assert_eq!(service.install(&source, true, &|| false)?, installed);
    Ok(())
}

#[test]
fn validation_and_collision_roll_back_unpublished_entries() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    let original = package(&source, "1.0.0")?;
    for (key, value) in [
        ("/compatibility/variant1", json!(">0.1.0")),
        ("/contributes/skills/0/path", json!("../hidden")),
        (
            "/contributes/capabilities/0/input_schema",
            json!("missing.json"),
        ),
        ("/contributes/capabilities/0/effect_class", json!("unknown")),
        ("/entrypoints/mcp_servers/0/command", json!("not argv")),
        ("/contributes", json!({"unknown":[]})),
    ] {
        let mut manifest = original.clone();
        *manifest.pointer_mut(key).unwrap() = value;
        fs::write(source.join(MANIFEST), manifest.to_string())?;
        assert!(service.install(&source, true, &|| false).is_err(), "{key}");
    }
    let mut invalid = original.clone();
    invalid["dependencies"] = json!({"plugins":{"example.missing":">=1.0.0"}});
    fs::write(source.join(MANIFEST), invalid.to_string())?;
    assert!(service.install(&source, true, &|| false).is_err());
    assert!(service.list_packages("", false, 10)?.is_empty());
    fs::write(source.join(MANIFEST), original.to_string())?;
    let installed = service.install(&source, true, &|| false)?;
    let mut conflict = original;
    conflict["id"] = "example.collision".into();
    fs::write(source.join(MANIFEST), conflict.to_string())?;
    assert!(service.install(&source, true, &|| false).is_err());
    assert_eq!(service.list_packages("", false, 10)?.len(), 1);
    assert_eq!(service.inspect(ID, "", "")?, installed);
    assert_eq!(
        fs::read_dir(tmp.path().join("extensions/packages"))?.count(),
        1
    );
    Ok(())
}

#[test]
fn cancellation_after_publish_retracts_source_and_database_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    package(&source, "1.0.0")?;
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    let dir = tmp.path().join("extensions/packages");
    let cancel = || dir.is_dir() && fs::read_dir(&dir).unwrap().count() > 0;
    assert!(service.install(&source, true, &cancel).is_err());
    assert!(service.list_packages("", false, 1)?.is_empty());
    assert!(!cancel());
    assert_eq!(service.install(&source, true, &|| false)?["active"], true);
    Ok(())
}

#[test]
fn interrupted_publication_is_rebuilt_from_verified_source() -> Result<()> {
    const CHILD: &str = "VARIANT1_TEST_INTERRUPTED_PUBLICATION";
    if std::env::var_os(CHILD).is_some() {
        let dir = std::env::current_dir()?;
        let source = dir.join("demo");
        let service = Extensions::open(&dir, "0.1.0", vec![])?;
        let identity = service.source_identity(&source)?;
        let published = dir
            .join("extensions/packages")
            .join(identity["package_digest"].as_str().unwrap())
            .join("source");
        service.install(&source, true, &|| {
            if published.is_dir() {
                std::process::exit(93);
            }
            false
        })?;
        panic!("publication interruption was not reached");
    }
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    package(&source, "1.0.0")?;
    let mut child = std::process::Command::new(std::env::current_exe()?);
    child
        .env_clear()
        .current_dir(tmp.path())
        .env(CHILD, "1")
        .args([
            "--exact",
            "interrupted_publication_is_rebuilt_from_verified_source",
        ]);
    #[cfg(windows)]
    child.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    assert_eq!(child.status()?.code(), Some(93));
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    assert!(service.list_packages("", false, 1)?.is_empty());
    let identity = service.source_identity(&source)?;
    let hash = identity["package_digest"].as_str().unwrap();
    let extensions = tmp.path().join("extensions");
    let published = extensions.join("packages").join(hash);
    let env = published.join("environment");
    fs::create_dir(&env)?;
    fs::write(env.join("stale"), "prior build")?;
    let marker = published.join(".variant1-publication");
    let saved = fs::read(&marker)?;
    fs::write(&marker, "0".repeat(64))?;
    assert!(service.install(&source, true, &|| false).is_err());
    assert!(env.join("stale").is_file());
    fs::write(&marker, saved)?;
    let extra = published.join("source/changed");
    fs::write(&extra, "unexpected source")?;
    assert!(service.install(&source, true, &|| false).is_err());
    assert!(extra.is_file());
    fs::remove_file(extra)?;
    let installed = service.install(&source, true, &|| false)?;
    assert_eq!(installed["package_digest"], hash);
    assert!(!env.join("stale").exists());
    let recovery = fs::read_dir(extensions.join("recovery"))?
        .next()
        .unwrap()?
        .path();
    assert_eq!(
        fs::read_to_string(recovery.join(hash).join("environment/stale"))?,
        "prior build"
    );
    let db = rusqlite::Connection::open(extensions.join("extensions.sqlite3"))?;
    assert!(!db
        .prepare("SELECT 1 FROM extension_publication_v2")?
        .exists([])?);
    let reopened = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    assert_eq!(reopened.inspect(ID, "", hash)?, installed);
    Ok(())
}

#[test]
fn unknown_publication_is_never_replaced_or_adopted() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    package(&source, "1.0.0")?;
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    let identity = service.source_identity(&source)?;
    let root = tmp
        .path()
        .join("extensions/packages")
        .join(identity["package_digest"].as_str().unwrap());
    package(&root.join("source"), "1.0.0")?;
    fs::write(root.join(".variant1-publication"), "a".repeat(64))?;
    fs::write(root.join("sentinel"), "unknown")?;
    assert!(service.install(&source, true, &|| false).is_err());
    assert_eq!(fs::read_to_string(root.join("sentinel"))?, "unknown");
    assert!(service.list_packages("", false, 1)?.is_empty());
    assert!(!tmp.path().join("extensions/recovery").exists());
    Ok(())
}

#[test]
fn dev_mount_is_chat_local_and_promotion_requires_unchanged_source() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    package(&source, "1.0.0")?;
    service.dev_mount(&source, "dev")?;
    assert_eq!(
        service.list_contributions(ID, "dev")?[0]["development"],
        true
    );
    assert!(service.list_contributions(ID, "other")?.is_empty());
    fs::write(source.join("skills/demo/SKILL.md"), "new content")?;
    assert!(service.promote_dev_mount("dev", ID, &|| false).is_err());
    assert!(service.list_contributions(ID, "dev").is_err());
    service.dev_mount(&source, "dev")?;
    let ready = service.promote_dev_mount("dev", ID, &|| false)?;
    assert!(service.list_contributions(ID, "dev")?[0]
        .get("development")
        .is_none());
    assert_eq!(
        service.read_resource(ID, "demo", "SKILL.md", "other")?["text"],
        "new content"
    );
    assert!(service
        .read_resource(ID, "demo", "../hidden", "other")
        .is_err());
    let stored = Path::new(ready["source_path"].as_str().unwrap()).join("skills/demo/SKILL.md");
    fs::write(&stored, "tampered")?;
    assert!(service
        .read_resource(ID, "demo", "SKILL.md", "other")
        .is_err());
    assert!(service.resolved_mcp_servers("other").is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn links_cannot_escape_package_or_replace_immutable_skill() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("demo");
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    package(&source, "1.0.0")?;
    let skill = source.join("skills/demo/SKILL.md");
    symlink(&skill, source.join("alias"))?;
    assert!(service.install(&source, true, &|| false).is_err());
    fs::remove_file(source.join("alias"))?;
    let ready = service.install(&source, true, &|| false)?;
    let stored = Path::new(ready["source_path"].as_str().unwrap()).join("skills/demo/SKILL.md");
    fs::remove_file(&stored)?;
    symlink(skill, stored)?;
    assert!(service
        .read_resource(ID, "demo", "SKILL.md", "other")
        .is_err());
    Ok(())
}

use variant1_runtime::extensions::PluginWorkers;

fn workers(path: &Path) -> Result<Option<(Extensions, PluginWorkers)>> {
    let python = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(if cfg!(windows) {
            "worker/.venv/Scripts/python.exe"
        } else {
            "worker/.venv/bin/python"
        });
    if !python.is_file() {
        return Ok(None);
    }
    let service = Extensions::open(path, "0.1.0", vec![])?.with_python(python)?;
    let source = path.join("executable");
    let mut manifest = package(&source, "1.0.0")?;
    manifest["entrypoints"]["python"] = json!({"module":"demo"});
    manifest["contributes"]["capabilities"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({"id":"demo.wait","handler":"demo:wait","effect_class":"read"}),
            json!({"id":"demo.slow-write","handler":"demo:wait","effect_class":"write"}),
            json!({"id":"demo.crash","handler":"demo:crash","effect_class":"read"}),
            json!({"id":"demo.write","handler":"demo:crash","effect_class":"write"}),
            json!({"id":"demo.failure","handler":"demo:failure","effect_class":"external_effect"}),
        ]);
    manifest["contributes"]["messaging_adapters"] =
        json!([{"id":"demo.chat","handler":"demo:chat"}]);
    fs::write(source.join(MANIFEST), manifest.to_string())?;
    fs::write(source.join("schemas/echo.json"),json!({"type":"object","required":["text"],"additionalProperties":false,
        "properties":{"text":{"type":"string","minLength":1},"count":{"type":"integer","minimum":0,"maximum":200000}}}).to_string())?;
    fs::write(
        source.join("demo.py"),
        r#"import asyncio, os, sys
from pathlib import Path

def echo(arguments, context):
    assert not any(k.upper().startswith("VARIANT1_RUST_") or k.upper() == "VARIANT1_SECRETSTORE_KEY" for k in os.environ)
    print('diagnostic')
    os.write(1, b'not protocol\n')
    os.write(2, b'x' * 90000)
    assert os.read(0, 1) == b''
    return {"pid": os.getpid(), "text": arguments["text"] * arguments.get("count", 1), "context": context}

async def wait(arguments, context):
    marker = Path(arguments["marker"])
    marker.write_text("started")
    try:
        await asyncio.sleep(arguments.get("delay", 60))
    except asyncio.CancelledError:
        marker.write_text("cancelled")
        raise
    marker.write_text("finished")
    return {"pid": os.getpid()}

def crash(arguments, context):
    path = Path(arguments["marker"])
    if not path.exists():
        path.write_text("one")
        os._exit(91)
    path.write_text("two")
    return "recovered"

def failure(arguments, context):
    raise ValueError("handler error")

def chat(arguments, context):
    return {arguments["token"]: [arguments["credentials"]["test"], arguments["text"]]}
"#,
    )?;
    service.install(source, true, &|| false)?;
    let workers = PluginWorkers::open(service.clone())?;
    Ok(Some((service, workers)))
}

fn call(name: &str, arguments: Value, key: &str) -> Value {
    json!({"package_id":ID,"contribution_id":format!("demo.{name}"),"arguments":arguments,"idempotency_key":key})
}

async fn wait_for(marker: &Path, text: &str) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fs::read_to_string(marker).as_deref().ok() != Some(text) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn real_worker_correlates_large_responses_validates_and_replays_only_equal_requests(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((service, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let context = json!({"chat_id":"c","nested_call_id":"a"});
    assert!(PluginWorkers::open(service.clone()).is_err());
    for bad in [
        json!({}),
        json!({"text":"a","extra":1}),
        json!({"text":"a","count":true}),
        json!({"text":"a","count":-1}),
    ] {
        assert!(host
            .invoke("c", &call("echo", bad, "echo"), &context)
            .await
            .is_err());
    }
    assert!(host.operations(10)?.is_empty());
    let args = call("echo", json!({"text":"a","count":120000}), "echo");
    let first = host.invoke("c", &args, &context).await?;
    assert_eq!(first["result"]["text"].as_str().unwrap().len(), 120000);
    assert_eq!(first["result"]["context"], context);
    let state = host.state();
    assert_eq!(state["workers"].as_array().unwrap().len(), 1);
    assert_eq!(state["workers"][0]["alive"], true);
    assert_eq!(state["workers"][0]["pid"], first["result"]["pid"]);
    let second = host
        .invoke("c", &args, &json!({"chat_id":"c","nested_call_id":"b"}))
        .await?;
    assert_eq!(second["operation_id"], first["operation_id"]);
    assert_eq!(second["replayed"], true);
    assert!(host
        .invoke("c", &args, &json!({"chat_id":"d"}))
        .await
        .is_err());
    let fresh = host
        .invoke("c", &call("echo", json!({"text":"ok"}), ""), &context)
        .await?;
    assert_eq!(fresh["result"]["pid"], first["result"]["pid"]);
    let err = host
        .invoke("c", &call("failure", json!({}), "fail"), &context)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("handler error"), "{err}");
    let mut stale = args.clone();
    stale["package_digest"] = "stale".into();
    assert!(host.invoke("c", &stale, &context).await.is_err());
    let package = service.inspect(ID, "", "")?;
    fs::write(
        Path::new(package["source_path"].as_str().unwrap()).join("demo.py"),
        "",
    )?;
    assert!(host.invoke("c", &args, &context).await.is_err());
    host.shutdown().await;
    assert_eq!(host.state()["workers"], json!([]));
    Ok(())
}

#[tokio::test]
async fn worker_loss_retries_reads_once_while_writes_are_fenced_across_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((service, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let read = call("crash", json!({"marker":tmp.path().join("read")}), "read");
    let write = call("write", json!({"marker":tmp.path().join("write")}), "write");
    let read_result = host.invoke("c", &read, &json!({})).await?;
    assert_eq!(read_result["attempt_count"], 2);
    assert_eq!(read_result["result"], "recovered");
    let error = host.invoke("c", &write, &json!({})).await.unwrap_err();
    assert!(is_unknown_effect(&error));
    assert!(error.to_string().contains("unknown_effect"), "{error}");
    host.shutdown().await;
    drop(host);
    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    db.execute(
        "UPDATE extension_worker_operation_v2 SET status='dispatched'",
        [],
    )?;
    let host = PluginWorkers::open(service)?;
    assert_eq!(
        host.state()["last_reconciliation"],
        json!({"safe_prepared":1,"unknown_effect":1})
    );
    let replay = host.invoke("c", &write, &json!({})).await.unwrap_err();
    assert!(is_unknown_effect(&replay));
    assert_eq!(replay.to_string(), error.to_string());
    assert_eq!(fs::read_to_string(tmp.path().join("write"))?, "one");
    assert_eq!(
        host.invoke("c", &read, &json!({})).await?["attempt_count"],
        3
    );
    host.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lost_plugin_settlement_keeps_the_dispatch_fence_and_does_not_repeat() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER block_settlement BEFORE UPDATE OF status ON extension_worker_operation_v2
         WHEN OLD.status='dispatched' AND NEW.status='unknown_effect'
         BEGIN SELECT RAISE(ABORT,'synthetic receipt loss'); END;",
    )?;
    let marker = tmp.path().join("effect");
    let write = call("write", json!({"marker":marker}), "write");
    let error = host.invoke("c", &write, &json!({})).await.unwrap_err();
    assert!(is_unknown_effect(&error));
    db.execute_batch("DROP TRIGGER block_settlement;")?;
    let replay = host.invoke("c", &write, &json!({})).await.unwrap_err();
    assert!(is_unknown_effect(&replay));
    let rows = host.operations(10)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "dispatched");
    assert_eq!(rows[0]["attempt_count"], 1);
    let id = rows[0]["operation_id"].as_str().unwrap();
    assert!(error.to_string().contains(id));
    assert_eq!(error.to_string(), replay.to_string());
    assert_eq!(fs::read_to_string(marker)?, "one");
    host.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lost_plugin_effect_reaches_the_kernel_and_replay_with_the_same_identity() -> Result<()> {
    use std::{sync::Arc, time::Duration};
    use variant1_runtime::{
        broker::{ToolRegistry, ToolRuntime},
        connectors::Connectors,
        kernel::{CellRequest, KernelConfig, KernelManager},
    };
    let tmp = tempfile::tempdir()?;
    let Some((service, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let worker = host.clone();
    let connectors = Connectors::open(tmp.path(), Arc::new(|_| Ok(vec![])))?.with_plugins(
        Arc::new(move |chat| service.resolved_plugins(chat)),
        Arc::new(move |call, args, cancel| {
            let worker = worker.clone();
            Box::pin(async move { worker.connector(&call, &args, &cancel).await })
        }),
    );
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let mut registry = ToolRegistry::default();
    connectors.register(&mut registry)?;
    let manager = KernelManager::open(KernelConfig::source(&app, tmp.path(), "plugin")?)?;
    let tools = ToolRuntime::with_registry(tmp.path(), "plugin", &manager, registry)?;
    let mut request = CellRequest {
        chat_id: "chat".into(),
        run_id: "run".into(),
        outer_tool_call_id: "outer".into(),
        execution_id: "plugin-loss".into(),
        generation: manager.generation("chat")?,
        cwd: tmp.path().into(),
        namespace: json!({}),
        code: r#"
from pathlib import Path
plugin, = connectors.search(query="demo")["plugins"]
for _ in range(2):
    try:
        plugin.invoke(contribution_id="demo.write",arguments={"marker":str(Path("effect").resolve())},idempotency_key="one")
    except Exception as error:
        assert error.code == "unknown_effect",str(error)
        assert error.receipt["status"] == "unknown_effect",error.receipt
        print(str(error))
    else:
        raise AssertionError("lost plugin operation returned success")
try:
    plugin.invoke(contribution_id="demo.failure",arguments={},idempotency_key="failure")
except Exception as error:
    assert error.code != "unknown_effect",str(error)
    assert error.receipt["status"] == "failed",error.receipt
else:
    raise AssertionError("failed handler returned success")
"#
        .into(),
        timeout: Some(Duration::from_secs(15)),
    };
    let handler = tools.prepare(&mut request, "operate")?;
    let (_keep, rx) = tokio::sync::watch::channel(false);
    let (progress, _events) = tokio::sync::mpsc::channel(32);
    let result = tokio::time::timeout(
        Duration::from_secs(25),
        manager.execute(request, handler, rx, progress),
    )
    .await??;
    connectors.shutdown().await?;
    host.shutdown().await;
    manager.shutdown().await?;
    tools.shutdown()?;
    assert_eq!(result.status, "ok", "{}", result.to_dict());
    let operations = host.operations(10)?;
    assert_eq!(operations.len(), 2);
    let lost = operations
        .iter()
        .find(|row| row["idempotency_key"] == "one")
        .unwrap();
    assert_eq!(lost["status"], "unknown_effect");
    assert_eq!(lost["attempt_count"], 1);
    let operation_id = lost["operation_id"].as_str().unwrap();
    assert_eq!(result.text.matches(operation_id).count(), 2);
    assert_eq!(fs::read_to_string(tmp.path().join("effect"))?, "one");
    Ok(())
}

#[tokio::test]
async fn targeted_cancellation_preserves_peers_and_submit_aliases_until_settlement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let marker = tmp.path().join("cancel");
    let peer_marker = tmp.path().join("peer");
    let mut request = call("wait", json!({"marker":marker}), "wait");
    request["request_id"] = "first".into();
    let accepted = host.submit("c", &request, &json!({})).await?;
    request["request_id"] = "second".into();
    let alias = host.submit("c", &request, &json!({})).await?;
    assert_eq!(accepted["operation_id"], alias["operation_id"]);
    wait_for(&marker, "started").await?;
    let peer = {
        let host = host.clone();
        let args = call("wait", json!({"marker":peer_marker,"delay":0.6}), "peer");
        tokio::spawn(async move { host.invoke("c", &args, &json!({})).await })
    };
    wait_for(&peer_marker, "started").await?;
    assert!(host.cancel("second"));
    wait_for(&marker, "cancelled").await?;
    assert_eq!(peer.await??["attempt_count"], 1);
    assert_eq!(
        host.operation(accepted["operation_id"].as_str().unwrap())?["status"],
        "failed"
    );
    assert!(!host.cancel("first"));
    let marker = tmp.path().join("active");
    let accepted = host
        .submit(
            "c",
            &call("wait", json!({"marker":marker}), "shutdown"),
            &json!({}),
        )
        .await?;
    wait_for(&marker, "started").await?;
    host.shutdown().await;
    assert_eq!(host.state()["workers"], json!([]));
    assert_eq!(
        host.operation(accepted["operation_id"].as_str().unwrap())?["status"],
        "failed"
    );
    Ok(())
}

#[tokio::test]
async fn messaging_worker_masks_credentials_in_results_and_durable_operations() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let args = call(
        "chat",
        json!({"token":"do-not-store","credentials":{"test":"other-secret"},"text":"ok"}),
        "send",
    );
    let receipt = host
        .invoke_messaging("c", &args, &json!({"surface":"messaging"}))
        .await?;
    assert_eq!(receipt["result"], json!({"[redacted]":["[redacted]","ok"]}));
    let operation = host.operation(receipt["operation_id"].as_str().unwrap())?;
    assert_eq!(operation["arguments"], json!({"text":"ok"}));
    assert!(!operation.to_string().contains("do-not-store"));
    assert!(!operation.to_string().contains("other-secret"));
    host.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn caller_drop_cancels_an_active_request_and_deadline_fences_a_write() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let marker = tmp.path().join("direct");
    let task = {
        let host = host.clone();
        let args = call("wait", json!({"marker":marker}), "direct");
        tokio::spawn(async move { host.invoke("c", &args, &json!({})).await })
    };
    wait_for(&marker, "started").await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    wait_for(&marker, "cancelled").await?;
    let deadline_marker = tmp.path().join("deadline");
    let mut args = call("slow-write", json!({"marker":deadline_marker}), "timed");
    args["deadline_ms"] = 200.into();
    let error = host.invoke("c", &args, &json!({})).await.unwrap_err();
    assert!(error.to_string().contains("unknown_effect"), "{error}");
    wait_for(&deadline_marker, "cancelled").await?;
    assert!(host.invoke("c", &args, &json!({})).await.is_err());
    host.shutdown().await;
    assert_eq!(host.state()["inflight"], 0);
    let rows = host.operations(10)?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["attempt_count"] == 1));
    Ok(())
}

#[tokio::test]
async fn concurrent_duplicates_return_one_durable_worker_result() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..8 {
        let worker = host.clone();
        let mut args = call(
            "wait",
            json!({"marker":tmp.path().join("one"),"delay":0.10}),
            "shared",
        );
        args["request_id"] = json!(format!("duplicate-{index}"));
        tasks.spawn(async move { worker.invoke("c", &args, &json!({})).await });
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut fresh = 0;
    while let Some(task) = tasks.join_next().await {
        let result = task??;
        ids.insert(result["operation_id"].as_str().unwrap().to_owned());
        fresh += usize::from(result["replayed"] == false);
    }
    assert_eq!(ids.len(), 1);
    assert_eq!(fresh, 1);
    let ledger = host.operations(10)?;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["attempt_count"], 1);
    host.shutdown().await;
    Ok(())
}

#[test]
fn source_identity_is_read_only_and_checked_install_pins_the_chosen_snapshot() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("plugin");
    let data = tmp.path().join("data");
    let service = Extensions::open(&data, "0.1.0", vec![])?;
    let mut manifest = package(&source, "1.0.0")?;
    manifest["compatibility"]["variant1"] = ">1.0.0".into();
    fs::write(source.join(MANIFEST), manifest.to_string())?;
    assert!(service.source_identity(&source).is_err());
    assert!(service.source_identity(tmp.path()).is_err());
    assert!(service
        .source_identity(&tmp.path().join("missing"))
        .is_err());
    assert!(!tmp.path().join("missing").exists());

    package(&source, "1.0.0")?;
    fs::write(
        source.join("requirements.txt"),
        "# validation must never run pip",
    )?;
    let identity = service.source_identity(&source)?;
    assert_eq!(identity["package_id"], ID);
    assert_eq!(identity["version"], "1.0.0");
    let hash = identity["package_digest"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    assert_eq!(service.source_identity(&source)?, identity);
    assert!(service.list_packages("", false, 1)?.is_empty());
    assert!(!data.join("extensions/packages").exists());

    fs::remove_file(source.join("requirements.txt"))?;
    let updated = service.source_identity(&source)?;
    assert_ne!(identity["package_digest"], updated["package_digest"]);
    assert!(service
        .install_checked(&source, true, &|| false, Some(hash), false)
        .is_err());
    assert!(service.list_packages("", false, 1)?.is_empty());
    assert!(!data.join("extensions/packages").exists());
    let pinned = updated["package_digest"].as_str().unwrap();
    let installed = service.install_checked(&source, true, &|| false, Some(pinned), false)?;
    assert_eq!(installed["package_digest"], pinned);
    package(&source, "2.0.0")?;
    assert!(service
        .install_checked(&source, true, &|| false, Some(pinned), true)
        .is_err());
    assert_eq!(service.inspect(ID, "", "")?["version"], "1.0.0");
    let next = service.source_identity(&source)?;
    let result = service.install_checked(
        &source,
        true,
        &|| false,
        next["package_digest"].as_str(),
        true,
    )?;
    assert_eq!(result["version"], "2.0.0");
    assert_eq!(result["package_digest"], next["package_digest"]);
    Ok(())
}

fn websocket_context(request: &str) -> Value {
    json!({"schema":"variant1.plugin-context.v1","surface":"websocket","chat_id":"c",
        "request_id":request,"work_scope":{"chat_id":"c"}})
}

#[test]
fn retired_chats_cannot_remount_repin_or_finish_promotion_after_reopen() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    let installed = tmp.path().join("installed");
    let source = tmp.path().join("development");
    package(&installed, "1.0.0")?;
    package(&source, "2.0.0")?;
    let original = service.install(&installed, true, &|| false)?;
    service.pin("c", ID, "1.0.0")?;
    for chat in ["C", "c"] {
        service.dev_mount(&source, chat)?;
    }
    let digest = service.dev_mount_digest("c", ID)?;
    for chat in ["", " ", "c ", " c", "c\0"] {
        assert!(service.clear_dev_mounts(chat).is_err());
    }
    let retired = std::cell::Cell::new(false);
    let revoke = || {
        if !retired.replace(true) {
            assert_eq!(service.clear_dev_mounts("c").unwrap(), 1);
        }
        false
    };
    assert!(service
        .promote_dev_mount_checked("c", ID, &digest, &revoke)
        .is_err());
    assert!(retired.get());
    assert_eq!(service.clear_dev_mounts("c")?, 0);
    assert_eq!(service.dev_mount_digest("C", ID)?, digest);
    assert!(source.join(MANIFEST).is_file());
    assert_eq!(
        service.inspect(ID, "1.0.0", "")?["package_digest"],
        original["package_digest"]
    );
    drop(service);

    let reopened = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    assert!(reopened.dev_mount(&source, "c").is_err());
    assert!(reopened.dev_mount_digest("c", ID).is_err());
    assert!(reopened.pin("c", ID, "").is_err());
    assert!(reopened.list_contributions(ID, "c").is_err());
    assert!(reopened.resolved_mcp_servers("c").is_err());
    assert!(reopened.skills().list("c").is_err());
    assert_eq!(reopened.clear_dev_mounts("c")?, 0);
    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    assert!(db
        .prepare("SELECT 1 FROM extension_pin_v2 WHERE chat_id='c'")?
        .exists([])?);
    assert!(!db
        .prepare("SELECT 1 FROM extension_dev_mount_v2 WHERE chat_id='c'")?
        .exists([])?);
    assert_eq!(reopened.dev_mount_digest("C", ID)?, digest);
    reopened.promote_dev_mount_checked("C", ID, &digest, &|| false)?;
    assert_eq!(reopened.resolved_plugins("C")?[0]["package_digest"], digest);
    assert!(reopened.resolved_plugins("c").is_err());
    assert!(source.join(MANIFEST).is_file());
    Ok(())
}

#[tokio::test]
async fn shutdown_drains_a_dropped_prepare_and_rejects_late_writes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((service, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let marker = tmp.path().join("blocked");
    let request = call("slow-write", json!({"marker":marker}), "prepare");
    let context = websocket_context("prepare");
    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    {
        let admission = host.submit("c", &request, &context);
        tokio::pin!(admission);
        tokio::select! {
            biased;
            result = &mut admission => panic!("unblocked admission {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
    }
    {
        let shutdown = host.shutdown();
        tokio::pin!(shutdown);
        tokio::select! {
            biased;
            _ = &mut shutdown => panic!("shutdown missed an outstanding ledger writer"),
            _ = tokio::task::yield_now() => {}
        }
        assert_eq!(host.state()["started"], false);
        assert!(host.cancel_chat("c").is_err());
        db.execute_batch("COMMIT")?;
        tokio::time::timeout(std::time::Duration::from_secs(5), shutdown).await?;
    }
    let rows = host.operations(10)?;
    assert!(rows.iter().all(|row| row["status"] == "prepared"));
    assert!(host.submit("c", &request, &context).await.is_err());
    assert!(host.cancel_chat("c").is_err());
    assert!(PluginWorkers::open(service.clone()).is_err());
    drop(host);
    let reopened = PluginWorkers::open(service)?;
    assert_eq!(reopened.operations(10)?, rows);
    assert!(!marker.exists());
    reopened.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn retirement_fences_blocked_plugin_admission_and_prepared_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let active = tmp.path().join("running");
    let blocked = tmp.path().join("blocked");
    let request = call("wait", json!({"marker":active}), "live");
    let pending = call("slow-write", json!({"marker":blocked}), "pending");
    let context = websocket_context("live");
    let live = host.submit("c", &request, &context).await?;
    wait_for(&active, "started").await?;

    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    db.execute(
        "INSERT INTO extension_worker_operation_v2(
             operation_id,dedupe_key,idempotency_key,request_fingerprint,
             package_id,package_digest,contribution_id,handler,effect_class,status,
             arguments_json,context_json,prepared_at)
         SELECT 'orphan','orphan','orphan',request_fingerprint,
                package_id,package_digest,contribution_id,handler,'write','prepared',
                arguments_json,context_json,prepared_at
           FROM extension_worker_operation_v2 WHERE operation_id=?",
        [live["operation_id"].as_str().unwrap()],
    )?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    let admission = host.submit("c", &pending, &context);
    tokio::pin!(admission);
    tokio::select! {
        biased;
        result = &mut admission => panic!("admission bypassed the locked ledger: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    let workers = host.clone();
    let retired = tokio::task::spawn_blocking(move || workers.cancel_chat("c"));
    wait_for(&active, "cancelled").await?;
    db.execute_batch("COMMIT")?;
    assert_eq!(retired.await??, 1);
    assert!(admission.await.is_err());
    settled(&host).await?;
    assert_eq!(host.operation("orphan")?["status"], "failed");
    assert!(host
        .operations(100)?
        .iter()
        .all(|r| r["status"] == "failed"));
    assert_eq!(host.cancel_chat("c")?, 0);
    assert!(!blocked.exists());
    host.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn retired_chat_signals_each_owned_plugin_once_without_touching_peer_aliases() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((service, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let read = tmp.path().join("read");
    let write = tmp.path().join("write");
    let peer = tmp.path().join("peer");
    let context = websocket_context("shared");
    let mut args = call("wait", json!({"marker":read}), "read");
    args["request_id"] = "shared".into();
    let target = host.submit("c", &args, &context).await?;
    let id = target["operation_id"].as_str().unwrap();
    args["request_id"] = "alias".into();
    let alias = host.submit("c", &args, &websocket_context("alias")).await?;
    assert_eq!(alias["operation_id"], id);
    let write_request = call("slow-write", json!({"marker":write}), "write");
    let effect = host.submit("c", &write_request, &json!({})).await?;
    let effect_id = effect["operation_id"].as_str().unwrap();
    let mut peer_context = context.clone();
    peer_context["chat_id"] = "C".into();
    peer_context["work_scope"]["chat_id"] = "C".into();
    let mut peer_args = call("wait", json!({"marker":peer}), "peer");
    peer_args["request_id"] = "shared".into();
    assert!(host.submit("C", &peer_args, &context).await.is_err());
    let mut mismatch = peer_context.clone();
    mismatch["work_scope"]["chat_id"] = "c".into();
    assert!(host.submit("C", &peer_args, &mismatch).await.is_err());
    let other = host.submit("C", &peer_args, &peer_context).await?;
    let peer_id = other["operation_id"].as_str().unwrap();
    for marker in [&read, &write, &peer] {
        wait_for(marker, "started").await?;
    }
    assert!(!host.cancel("shared"));
    for chat in ["", " ", "c ", " c", "c\0"] {
        assert!(host.cancel_chat(chat).is_err());
    }
    assert_eq!(host.cancel_chat("c")?, 2);
    assert_eq!(host.cancel_chat("c")?, 0);
    assert!(!host.cancel_websocket("c", "shared", peer_id)?);
    assert!(!host.cancel_websocket("c", "alias", id)?);
    assert_eq!(host.operation(id)?["status"], "failed");
    assert_eq!(host.operation(effect_id)?["status"], "unknown_effect");
    assert_eq!(host.operation(peer_id)?["status"], "dispatched");
    wait_for(&read, "cancelled").await?;
    wait_for(&write, "cancelled").await?;
    assert_eq!(fs::read_to_string(&peer)?, "started");
    assert!(host.cancel_websocket("C", "shared", peer_id)?);
    wait_for(&peer, "cancelled").await?;
    settled(&host).await?;
    assert!(host
        .submit("c", &args, &websocket_context("alias"))
        .await
        .is_err());
    host.shutdown().await;
    drop(host);

    let host = PluginWorkers::open(service)?;
    assert!(host.submit("c", &write_request, &json!({})).await.is_err());
    let fresh = call("echo", json!({"text":"test"}), "fresh");
    assert!(host.invoke("c", &fresh, &json!({})).await.is_err());
    assert_eq!(
        host.invoke("C", &fresh, &json!({})).await?["result"]["text"],
        "test"
    );
    assert_eq!(host.operation(effect_id)?["attempt_count"], 1);
    assert_eq!(host.cancel_chat("c")?, 0);
    assert_eq!(fs::read_to_string(&write)?, "cancelled");
    host.shutdown().await;
    Ok(())
}

async fn settled(host: &PluginWorkers) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while host.state()["inflight"] != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn websocket_cancel_checks_durable_surface_both_chat_ids_and_exact_pending_target(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let marker = tmp.path().join("websocket");
    let mut args = call("wait", json!({"marker":marker}), "websocket");
    args["request_id"] = "primary".into();
    let accepted = host
        .submit("c", &args, &websocket_context("primary"))
        .await?;
    let id = accepted["operation_id"].as_str().unwrap();
    args["request_id"] = "alias".into();
    let alias = host.submit("c", &args, &websocket_context("alias")).await?;
    assert_eq!(alias["operation_id"], id);
    wait_for(&marker, "started").await?;

    assert!(host.cancel_websocket("", "alias", "").is_err());
    assert!(host.cancel_websocket("c", "", "").is_err());
    assert!(!host.cancel_websocket("other", "alias", id)?);
    assert!(!host.cancel_websocket("other", "", id)?);
    assert!(!host.cancel_websocket("c", "alias", "different")?);
    assert!(!host.cancel_websocket("c", "missing", id)?);
    assert!(!host.cancel_websocket("c", " primary ", "")?);
    assert!(!host.cancel_websocket("c", "", "alias")?);

    let db = rusqlite::Connection::open(tmp.path().join("extensions/extensions.sqlite3"))?;
    let replace = |context: &Value| -> Result<()> {
        db.execute(
            "UPDATE extension_worker_operation_v2 SET context_json=? WHERE operation_id=?",
            rusqlite::params![context.to_string(), id],
        )?;
        Ok(())
    };
    for (path, value) in [
        ("/surface", json!("kernel")),
        ("/chat_id", json!("other")),
        ("/work_scope/chat_id", json!("other")),
        ("/work_scope", Value::Null),
    ] {
        let mut context = websocket_context("primary");
        *context.pointer_mut(path).unwrap() = value;
        replace(&context)?;
        assert!(!host.cancel_websocket("c", "primary", "")?, "{path}");
        assert!(!host.cancel_websocket("c", "", id)?, "{path}");
    }
    replace(&websocket_context("primary"))?;
    assert_eq!(fs::read_to_string(&marker)?, "started");
    assert!(host.cancel_websocket("c", "alias", id)?);
    assert!(!host.cancel_websocket("c", "primary", id)?);
    wait_for(&marker, "cancelled").await?;
    settled(&host).await?;
    assert_eq!(host.operation(id)?["status"], "failed");
    assert!(!host.cancel_websocket("c", "alias", "")?);
    assert!(!host.cancel_websocket("c", "", id)?);
    host.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn websocket_cancel_never_redirects_a_stale_operation_to_a_reused_alias() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some((_, host)) = workers(tmp.path())? else {
        return Ok(());
    };
    let mut first = call("echo", json!({"text":"done"}), "first");
    first["request_id"] = "common".into();
    let previous = host
        .invoke("c", &first, &websocket_context("common"))
        .await?;
    let stale = previous["operation_id"].as_str().unwrap();
    let marker = tmp.path().join("current");
    let mut pending = call("wait", json!({"marker":marker}), "second");
    pending["request_id"] = "common".into();
    let accepted = host
        .submit("c", &pending, &websocket_context("common"))
        .await?;
    let current = accepted["operation_id"].as_str().unwrap();
    assert_ne!(current, stale);
    pending["request_id"] = stale.into();
    let alias = host
        .submit("c", &pending, &websocket_context(stale))
        .await?;
    assert_eq!(alias["operation_id"], current);
    wait_for(&marker, "started").await?;
    assert!(!host.cancel_websocket("c", "common", stale)?);
    assert!(!host.cancel_websocket("c", "", stale)?);
    assert!(host.cancel_websocket("c", "", current)?);
    wait_for(&marker, "cancelled").await?;
    settled(&host).await?;
    assert_eq!(host.operation(stale)?["status"], "succeeded");

    let last = tmp.path().join("alias-only");
    let mut request = call("wait", json!({"marker":last}), "alias-only");
    request["request_id"] = "last".into();
    host.submit("c", &request, &websocket_context("last"))
        .await?;
    wait_for(&last, "started").await?;
    assert!(host.cancel_websocket("c", "last", "")?);
    wait_for(&last, "cancelled").await?;
    host.shutdown().await;
    Ok(())
}

#[test]
fn promotion_consumes_only_the_approved_mount_in_the_activation_transaction() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let service = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    let source = tmp.path().join("approved");
    let replacement = tmp.path().join("replacement");
    package(&source, "1.0.0")?;
    package(&replacement, "2.0.0")?;
    service.dev_mount(&source, "c")?;
    let approved = service.dev_mount_digest("c", ID)?;
    assert_eq!(
        approved,
        service.source_identity(&source)?["package_digest"]
    );
    assert!(service.dev_mount_digest("other", ID).is_err());
    assert!(service
        .promote_dev_mount_checked("other", ID, &approved, &|| false)
        .is_err());

    fs::write(source.join("extra"), "changed")?;
    assert!(service.dev_mount_digest("c", ID).is_err());
    assert!(service
        .promote_dev_mount_checked("c", ID, &approved, &|| false)
        .is_err());
    fs::remove_file(source.join("extra"))?;
    assert_eq!(approved, service.dev_mount_digest("c", ID)?);

    let swapped = std::cell::Cell::new(false);
    let remount = || {
        if !swapped.replace(true) {
            service.dev_mount(&replacement, "c").unwrap();
        }
        false
    };
    assert!(service
        .promote_dev_mount_checked("c", ID, &approved, &remount)
        .is_err());
    assert!(swapped.get());
    let updated = service.dev_mount_digest("c", ID)?;
    assert_ne!(updated, approved);
    assert!(service
        .promote_dev_mount_checked("c", ID, &approved, &|| false)
        .is_err());
    assert!(service.list_packages("", false, 20)?.is_empty());
    assert!(service
        .promote_dev_mount_checked("c", ID, &updated, &|| true)
        .is_err());
    assert_eq!(updated, service.dev_mount_digest("c", ID)?);
    let installed = service.promote_dev_mount_checked("c", ID, &updated, &|| false)?;
    assert_eq!(installed["version"], "2.0.0");
    assert_eq!(installed["package_digest"], updated);
    assert!(service.dev_mount_digest("c", ID).is_err());

    service.dev_mount(&replacement, "c")?;
    service.dev_mount(&replacement, "other")?;
    service.set_enabled(ID, false)?;
    let ready = service.promote_dev_mount_checked("c", ID, &updated, &|| false)?;
    assert_eq!(ready["active"], true);
    assert!(service.dev_mount_digest("c", ID).is_err());
    assert_eq!(service.dev_mount_digest("other", ID)?, updated);
    Ok(())
}
