#[path = "model_local/build.rs"]
mod build;

use axum::{routing::get, Json, Router};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, time::Duration};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
use tempfile::TempDir;
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};
use variant1_host::models::{ChatClient, ChatOptions, LocalEngine};

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bin = root.join("bin");
        Self {
            _temp: temp,
            root,
            bin,
        }
    }

    fn model(&self, name: &str) -> String {
        let path = self.root.join("models/user").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"simulated fixture").unwrap();
        let text = path.to_str().unwrap();
        text.strip_prefix(r"\\?\").unwrap_or(text).to_owned()
    }

    fn settings(&self, model: &str) -> Value {
        json!({"mode":"local","local":{
            "model":model,"binary":"bin/llama-server.exe","ctx_size":"auto",
            "backend":"cpu","port":0,"parallel":6,"flash_attn":true
        },"action_surface":{"support_matrix":[
            {"profile":"trusted-local.v1","provider":"local","model":"*.gguf","adapter":"llama_cpp.chat_completions","status":"developer"},
            {"profile":"trusted-local.v1","provider":"local","model":"revoked.gguf","status":"revoked"}
        ]}})
    }

    fn engine(&self, model: &str) -> LocalEngine {
        LocalEngine::new(&self.settings(model), &self.root, &self.root).unwrap()
    }

    fn starts(&self) -> Vec<(u32, String)> {
        fs::read_to_string(self.bin.join("starts"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split('\t').collect();
                Some((fields.first()?.parse().ok()?, fields.get(2)?.to_string()))
            })
            .collect()
    }

    fn child(&self, pid: u32) -> Option<u32> {
        fs::read_to_string(self.bin.join(format!("{pid}.child")))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    async fn gone(&self, pid: u32) {
        let child = self.child(pid);
        let targets: Vec<_> = [Some(pid), child]
            .into_iter()
            .flatten()
            .map(Pid::from_u32)
            .collect();
        until(|| {
            let mut system = System::new();
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&targets),
                true,
                ProcessRefreshKind::nothing().without_tasks(),
            );
            targets.iter().all(|id| {
                system.process(*id).is_none_or(|p| {
                    matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead)
                })
            })
        })
        .await;
    }
}

async fn until(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !check() {
            sleep(Duration::from_millis(15)).await
        }
    })
    .await
    .expect("local engine transition timed out")
}

fn pid(engine: &LocalEngine) -> u32 {
    engine.status()["pid"].as_u64().unwrap() as u32
}

#[test]
fn only_current_scanned_files_are_selectable_and_explicit_denial_wins() {
    let fixture = Fixture::new();
    let model = fixture.model("family/Llama-3-2-Instruct.gguf");
    let projector = fixture.model("family/mmproj-Llama-3-2-Instruct.gguf");
    fixture.model("family/mmproj-Llama-3-1-Instruct.gguf");
    fixture.model("family/Other-00001-of-00002.gguf");
    fixture.model("family/Other-00002-of-00002.gguf");
    fixture.model("family/revoked.gguf");
    fixture.model("family/notes.txt");
    let outside = fixture.root.join("outside.gguf");
    fs::write(&outside, b"not in library").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside, fixture.root.join("models/user/linked.gguf")).unwrap();
        symlink(&fixture.root, fixture.root.join("models/user/loop")).unwrap();
    }
    let engine = fixture.engine("models/user/family/Llama-3-2-Instruct.gguf");
    let listed = engine.models().unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 3);
    assert_eq!(listed["items"][0]["mmproj"], projector);
    assert_eq!(listed["current"], model);
    assert_eq!(engine.default_model(), "");
    assert!(engine.target(&model).is_none());
    assert_eq!(
        engine.provider("").unwrap()["models"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for source in [
        outside.to_str().unwrap(),
        "../../outside.gguf",
        "linked.gguf",
        "family/revoked.gguf",
        "family/Other-00002-of-00002.gguf",
    ] {
        assert_eq!(fixture.engine(source).current(), "");
    }
    fs::remove_file(&model).unwrap();
    assert_eq!(engine.current(), "");
    assert_eq!(engine.status()["model"], "");
    assert_eq!(engine.status()["mmproj"], "");
    assert_eq!(
        fixture.engine("family/Llama-3-2-Instruct.gguf").current(),
        ""
    );
}

#[test]
fn selection_requires_a_complete_single_copy_of_each_shard() {
    let fixture = Fixture::new();
    let first = fixture.model("nested/Primary-00001-of-00003.gguf");
    let end = fixture.model("nested/Primary-00003-of-00003.gguf");
    assert!(fixture.engine(&first).current().is_empty());
    assert!(fixture.engine(&end).current().is_empty());
    let second = fixture.model("nested/Primary-00002-of-00003.gguf");
    let engine = fixture.engine(&first);
    assert_eq!(engine.current(), first);
    let old = engine.file_identity(&first).unwrap();
    let saved = fixture.root.join("saved");
    fs::rename(&second, &saved).unwrap();
    assert!(engine.models().unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    fs::hard_link(&saved, &second).unwrap();
    assert!(engine.file_identity(&first).is_err());
    fs::remove_file(&second).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&saved, &second).unwrap();
        assert!(engine.file_identity(&first).is_err());
        fs::remove_file(&second).unwrap();
    }
    fs::write(
        &second,
        vec![b'Z'; fs::metadata(&saved).unwrap().len() as usize],
    )
    .unwrap();
    assert_ne!(engine.file_identity(&first).unwrap(), old);
    assert_eq!(engine.current(), "");
    assert_eq!(engine.models().unwrap()["current"], "");
    assert_eq!(fixture.engine(&first).current(), first);
    let malformed = fixture.model("nested/Zero-00001-of-00000.gguf");
    assert!(fixture.engine(&malformed).current().is_empty());
}

#[tokio::test]
async fn changing_a_live_secondary_shard_retires_the_process_and_blocks_stale_launch() {
    let fixture = Fixture::new();
    build::simulator(&fixture.bin);
    let first = fixture.model("part-00001-of-00002.gguf");
    let second = fixture.model("part-00002-of-00002.gguf");
    let engine = fixture.engine(&first);
    let old = engine.file_identity(&first).unwrap();
    drop(engine.acquire(&first).await.unwrap());
    let original = pid(&engine);
    fs::rename(&second, fixture.root.join("old-part")).unwrap();
    fixture.model("part-00002-of-00002.gguf");
    assert!(engine.acquire(&first).await.is_err());
    fixture.gone(original).await;
    assert_eq!(engine.status()["ready"], false);
    assert!(engine
        .select_cancellable(
            &first,
            "",
            None,
            Some(&old),
            Default::default(),
            |_, _| panic!("stale selection")
        )
        .await
        .is_err());
    assert_eq!(fixture.starts().len(), 1);
    engine.select(&first, "", |_, _| Ok(())).await.unwrap();
    assert_eq!(engine.current(), first);
    engine.shutdown().await.unwrap();
}

#[test]
fn rejects_untrusted_endpoints_and_launch_overrides_before_spawn() {
    let fixture = Fixture::new();
    let model = fixture.model("model.gguf");
    for (field, data) in [
        ("host", json!("0.0.0.0")),
        ("host", json!("example.invalid")),
        ("host", json!("192.0.2.7")),
        ("port", json!(-1)),
        ("port", json!(65536)),
        ("extra_args", json!(["--port", "8088"])),
        (
            "extra_args",
            json!(["--model-url", "http://127.0.0.1/model"]),
        ),
        ("extra_args", json!(["--host=0.0.0.0"])),
        ("device", json!("--port")),
    ] {
        let mut cfg = fixture.settings(&model);
        cfg["local"][field] = data;
        assert!(LocalEngine::new(&cfg, &fixture.root, &fixture.root).is_err());
    }
    assert!(fixture.starts().is_empty());
}

#[tokio::test]
async fn owned_local_stream_switch_rollback_orphans_eject_and_shutdown() {
    let fixture = Fixture::new();
    build::simulator(&fixture.bin);
    let first = fixture.model("folder/drain.gguf");
    let second = fixture.model("next.gguf");
    let abort = fixture.model("abort.gguf");
    let wrong = fixture.model("wrong.gguf");
    let wait = fixture.model("wait.gguf");
    let blocked = fixture.model("revoked.gguf");
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    occupied.set_nonblocking(true).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let mut cfg = fixture.settings("models/folder/drain.gguf");
    cfg["local"]["port"] = port.into();
    let engine = LocalEngine::new(&cfg, &fixture.root, &fixture.root).unwrap();
    assert_eq!(engine.default_model(), first);
    assert_eq!(
        engine.projection_route("drain.gguf").unwrap()["model"],
        first
    );
    assert!(engine.target(&blocked).is_none());
    assert!(engine.acquire(&second).await.is_err());
    assert!(fixture.starts().is_empty());
    fixture.model("elsewhere/drain.gguf");
    assert!(engine.acquire("drain.gguf").await.is_err());
    let lease = engine.acquire(&first).await.unwrap();
    let running = pid(&engine);
    assert!(fixture.child(running).is_some());
    assert_eq!(engine.status()["effective_context"], 9216);
    assert_eq!(
        engine.status()["effective_context_source"],
        "llama_props_loaded_slot"
    );
    assert_eq!(engine.status()["effective_launch"]["parallel_slots"], 1);
    assert_eq!(engine.status()["effective_launch"]["cache_type_k"], "q8_0");
    assert_eq!(engine.status()["supports_reasoning"], true);
    assert_ne!(lease.profile.base_url(), format!("http://127.0.0.1:{port}"));
    assert!(occupied.accept().is_err());
    let args = fs::read_to_string(fixture.bin.join(format!("{running}.argv"))).unwrap();
    assert!(args.contains("-ngl\n0"));
    assert!(args.contains("-fit\non"));
    assert!(args.contains("--device\nnone"));
    assert!(!args.contains("--cache-ram"));
    let request = lease
        .profile
        .prepare(
            &[json!({"role":"user","content":"fixture"})],
            &ChatOptions::default(),
        )
        .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let result = ChatClient::loopback()
        .unwrap()
        .stream(request, tx, std::future::pending())
        .await
        .unwrap();
    assert_eq!(result.text, "local reply");
    let payload: Value =
        serde_json::from_slice(&fs::read(fixture.bin.join(format!("{running}.request"))).unwrap())
            .unwrap();
    assert!(payload.get("model").is_none());
    assert_eq!(payload["chat_template_kwargs"]["enable_thinking"], false);
    let queued = {
        let engine = engine.clone();
        let abort = abort.clone();
        tokio::spawn(async move { engine.select(&abort, "", |_, _| panic!("superseded")).await })
    };
    until(|| engine.status()["switching"] == true).await;
    let next = {
        let engine = engine.clone();
        let second = second.clone();
        tokio::spawn(async move {
            engine
                .select(&second.clone(), "", move |model, _| {
                    assert_eq!(model, second);
                    Ok(())
                })
                .await
        })
    };
    until(|| engine.models().unwrap()["current"] == second).await;
    assert_eq!(pid(&engine), running);
    drop(lease);
    assert!(queued.await.unwrap().is_err());
    next.await.unwrap().unwrap();
    fixture.gone(running).await;
    assert_eq!(fixture.starts().len(), 2);
    assert_eq!(engine.default_model(), second);
    assert!(engine.acquire(&first).await.is_err());
    let previous = pid(&engine);
    assert!(engine.select(&blocked, "", |_, _| panic!()).await.is_err());
    assert!(engine
        .select(&first, &second, |_, _| panic!())
        .await
        .is_err());
    assert_eq!(pid(&engine), previous);
    for bad in [&abort, &wrong, &first] {
        let before = pid(&engine);
        assert!(engine
            .select(bad, "", |_, _| anyhow::bail!("fixture failed write"))
            .await
            .is_err());
        fixture.gone(before).await;
        assert_eq!(engine.default_model(), second);
        assert_eq!(engine.status()["ready"], true);
    }
    let after = pid(&engine);
    let base = engine
        .acquire(&second)
        .await
        .unwrap()
        .profile
        .base_url()
        .to_owned();
    assert_eq!(after, pid(&engine));
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/exit"))
        .send()
        .await
        .unwrap();
    fixture.gone(after).await;
    assert_eq!(engine.status()["ready"], false);
    drop(engine.acquire(&second).await.unwrap());
    let last = pid(&engine);
    assert_ne!(last, after);
    assert_eq!(engine.eject().await.unwrap()["status"], "ejected");
    fixture.gone(last).await;
    assert_eq!(engine.current(), second);
    let loading = {
        let engine = engine.clone();
        tokio::spawn(async move {
            engine
                .select(&wait, "", |_, _| panic!("shutdown must not save"))
                .await
        })
    };
    until(|| {
        fixture
            .starts()
            .last()
            .is_some_and(|(pid, name)| name == "wait.gguf" && fixture.child(*pid).is_some())
    })
    .await;
    timeout(Duration::from_secs(4), engine.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(loading.await.unwrap().is_err());
    assert!(engine.acquire(&second).await.is_err());
    for (pid, _) in fixture.starts() {
        fixture.gone(pid).await;
    }
    fs::write(fixture.bin.join("stall_probe"), b"").unwrap();
    let stopping = fixture.engine("next.gguf");
    let acquiring = {
        let engine = stopping.clone();
        tokio::spawn(async move { engine.acquire("next.gguf").await })
    };
    let path = fixture.bin.join("probe.pid");
    until(|| fs::read_to_string(&path).is_ok_and(|s| s.parse::<u32>().is_ok())).await;
    let probe = fs::read_to_string(&path).unwrap().parse().unwrap();
    timeout(Duration::from_secs(4), stopping.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(acquiring.await.unwrap().is_err());
    fixture.gone(probe).await;
}

#[tokio::test]
async fn external_process_requires_exact_loaded_path_and_is_never_terminated() {
    let fixture = Fixture::new();
    let path = fixture.model("borrowed.gguf");
    let other = fixture.model("another.gguf");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let props = json!({"model_path":path,"slots":[{"ctx_size":8192}]});
    let (seen, mut observed) = mpsc::channel(1);
    let app = Router::new()
        .fallback(move || async move {
            let _ = seen.try_send(());
            Json(json!({"input_tokens":1}))
        })
        .route("/health", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/props", get(move || async move { Json(props) }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut cfg = fixture.settings(&other);
    cfg["local"]["autostart"] = false.into();
    cfg["local"]["port"] = port.into();
    let open = |config: &Value| LocalEngine::new(config, &fixture.root, &fixture.root).unwrap();
    assert!(open(&cfg).acquire(&other).await.is_err());
    cfg["local"]["model"] = json!(path);
    let engine = open(&cfg);
    let lease = engine.acquire(&path).await.unwrap();
    let request = lease
        .profile
        .prepare(
            &[json!({"role":"user","content":"no counting on a borrowed server"})],
            &ChatOptions::default(),
        )
        .unwrap();
    assert!(lease.count_prompt(&request).await.unwrap().is_none());
    assert!(matches!(
        observed.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(lease);
    assert_eq!(engine.status()["pid"], Value::Null);
    assert_eq!(engine.status()["managed"], false);
    assert_eq!(engine.status()["effective_context"], 8192);
    engine.eject().await.unwrap();
    drop(engine.acquire(&path).await.unwrap());
    engine.shutdown().await.unwrap();
    drop(open(&cfg).acquire(&path).await.unwrap());
    task.abort();
}

#[test]
#[ignore = "requires backend Python"]
fn inventory_projectors_and_download_hashes_match_python() {
    let fixture = Fixture::new();
    fixture.model("Qwen-3-Vision-Q6.gguf");
    fixture.model("mmproj-Qwen-3-Vision-f16.gguf");
    fixture.model("nested/alpha-00001-of-00002.gguf");
    fixture.model("nested/alpha-00002-of-00002.gguf");
    fixture.model("nested/projector.txt");
    let backend = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut command = std::process::Command::new(python);
    command
        .env_clear()
        .current_dir(&fixture.root)
        .env("HOME", &fixture.root)
        .env("USERPROFILE", &fixture.root);
    for name in ["PATH", "SYSTEMROOT", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let out=command.args(["-I","-B","-X","utf8","-c",r#"
import sys,json,hashlib,os
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from model_runtime.model_download import download_id
from model_runtime.engine_manager import scan_models
repo,revision='example/synthetic','a'*40
paths=['weights/नमस्ते-3.gguf','projectors/mmproj-Vision.gguf']
folder=Path.cwd()/'models'/'user'/'huggingface'/download_id(repo,revision,paths)
for name in paths:
    target=folder/name
    target.parent.mkdir(parents=True,exist_ok=True)
    target.write_bytes(b'simulated')
(folder/'variant1-download.json').write_text(json.dumps(dict(repo=repo,revision=revision,paths=paths,projector=paths[1])),encoding='utf-8')
items=scan_models(str(Path.cwd()))
for item in items:
    name=os.path.normcase(os.path.abspath(item['path']))
    item.update(id='local_'+hashlib.sha256(name.encode()).hexdigest()[:24],managed_download=bool(item.get('source')),source=item.get('source') or {},active=False)
print(json.dumps(items))
"#]).arg(&backend).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let engine = fixture.engine("");
    #[cfg(windows)]
    {
        let normalized = |mut rows: Vec<Value>| {
            for row in &mut rows {
                for field in ["path", "mmproj"] {
                    let value = row[field].as_str().unwrap();
                    row[field] = Value::String(value.replace('/', "\\"));
                }
            }
            rows
        };
        assert_eq!(
            normalized(engine.installed().unwrap()),
            normalized(expected.clone())
        );
    }
    #[cfg(not(windows))]
    assert_eq!(engine.installed().unwrap(), expected);
    let previous = expected
        .iter()
        .find(|v| v["managed_download"] == true)
        .unwrap();
    let path = PathBuf::from(previous["path"].as_str().unwrap());
    let manifest = path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("variant1-download.json");
    fs::write(manifest, b"{}").unwrap();
    assert!(engine
        .installed()
        .unwrap()
        .iter()
        .all(|v| v["managed_download"] == false));
}
