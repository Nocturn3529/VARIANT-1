use super::*;
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Router,
};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

const REV: &str = "1234567890abcdef1234567890abcdef12345678";
const REPO: &str = "test/models";

fn part(path: &str, data: &[u8]) -> Value {
    json!({"rfilename":path,"size":data.len(),"lfs":{"size":data.len(),"sha256":format!("{:x}",Sha256::digest(data))}})
}

fn message(name: &str) -> Value {
    json!({"repo":REPO,"revision":"main","paths":[name],"request_id":"fixture"})
}

#[derive(Default)]
struct Remote {
    calls: AtomicUsize,
    waiting: Notify,
}

async fn reply(State(state): State<Arc<Remote>>, request: Request) -> Response {
    state.calls.fetch_add(1, Ordering::Relaxed);
    if request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        != Some("Bearer fixture-token")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let path = request.uri().path();
    if path == "/api/models" {
        let query = request.uri().query().unwrap();
        assert!(query.contains("limit=50") && query.contains("filter=gguf"));
        return axum::Json(json!([{"id":"test/models","gated":"manual"},{"id":"../fake"}]))
            .into_response();
    }
    if path == "/api/models/test/models/revision/main" {
        assert_eq!(request.uri().query(), Some("blobs=true"));
        return axum::Json(json!({"sha":REV,"id":REPO,"siblings":[
            part("nested/test.gguf",b"GGUFdata"),part("mmproj.gguf",b"GGUFproj"),
            part("bad.gguf",b"GGUFoops"),part("short.gguf",b"GGUFless"),
            part("magic.gguf",b"NOSGdata"), part("wait.gguf",b"GGUFdata"),
            part("foreign.gguf",b"GGUFdata")
        ]}))
        .into_response();
    }
    let prefix = format!("/test/models/resolve/{REV}/");
    match path.strip_prefix(&prefix) {
        Some("nested/test.gguf") => {
            axum::response::Redirect::temporary("/download/file").into_response()
        }
        Some("mmproj.gguf") => "GGUFproj".into_response(),
        Some("short.gguf") => "GGUF".into_response(),
        Some("bad.gguf") => "GGUFData".into_response(),
        Some("magic.gguf") => "NOSGdata".into_response(),
        Some("wait.gguf") => {
            state.waiting.notify_one();
            tokio::time::sleep(Duration::from_secs(20)).await;
            "GGUFdata".into_response()
        }
        Some("foreign.gguf") => {
            axum::response::Redirect::temporary("http://invalid.example/deny").into_response()
        }
        None if path == "/download/file" => "GGUFdata".into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn fixture() -> (Hub, Arc<Remote>) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Hub::new(Some("fixture-token".to_owned()))
        .unwrap()
        .fixture(socket.local_addr().unwrap());
    let state = Arc::new(Remote::default());
    let app = Router::new().fallback(reply).with_state(state.clone());
    tokio::spawn(async move {
        axum::serve(socket, app).await.unwrap();
    });
    (http, state)
}

async fn settle(owner: &Downloads) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            {
                let state = owner.history().unwrap();
                if state.active.is_empty() {
                    return state.jobs[0].clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn pinned_transfer_publishes_a_complete_manifest_and_preserves_idempotency() -> Result<()> {
    let (http, remote) = fixture().await;
    let results = http.search("Δ", 500).await?;
    assert_eq!(results["items"].as_array().unwrap().len(), 1);
    assert_eq!(results["items"][0]["gated"], true);
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let downloads = &engine.0.downloads;
    let mut request = message("nested/test.gguf");
    request["paths"] = json!(["nested/test.gguf", "mmproj.gguf"]);
    let receipt = downloads.begin(http, &request).await?;
    let job = settle(downloads).await;
    assert_eq!(job["status"], "done");
    assert_eq!(job["id"], receipt["id"]);
    assert_eq!(job["done_bytes"], 16);
    assert_eq!(job["revision"], REV);
    let rows = engine.installed()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["managed_download"], true);
    assert_eq!(rows[0]["source"]["projector"], "mmproj.gguf");
    assert_eq!(
        std::fs::read(rows[0]["path"].as_str().unwrap())?,
        b"GGUFdata"
    );
    assert_eq!(
        std::fs::read(rows[0]["mmproj"].as_str().unwrap())?,
        b"GGUFproj"
    );
    assert_eq!(remote.calls.load(Ordering::Relaxed), 5);
    drop(engine);
    let restored = LocalEngine::unavailable(tmp.path())?;
    let (api, unused) = fixture().await;
    assert_eq!(restored.0.downloads.begin(api, &request).await?, job);
    let (api, _) = fixture().await;
    assert!(restored
        .0
        .downloads
        .begin(api, &message("other.gguf"))
        .await
        .is_err());
    assert_eq!(unused.calls.load(Ordering::Relaxed), 0);
    assert!(
        !std::fs::read_to_string(tmp.path().join("models/download-jobs.json"))?
            .contains("fixture-token")
    );
    Ok(())
}

#[tokio::test]
async fn wrong_size_digest_magic_and_cross_origin_redirect_never_publish() -> Result<()> {
    for path in ["bad.gguf", "short.gguf", "magic.gguf", "foreign.gguf"] {
        let (http, remote) = fixture().await;
        let tmp = tempfile::tempdir()?;
        let engine = LocalEngine::unavailable(tmp.path())?;
        let state = &engine.0.downloads;
        state.begin(http, &message(path)).await?;
        assert_eq!(settle(state).await["status"], "failed");
        assert_eq!(remote.calls.load(Ordering::Relaxed), 2);
        assert!(engine.installed()?.is_empty());
        assert_eq!(tmp.path().join("models/.downloads").read_dir()?.count(), 0);
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_and_shutdown_settle_inflight_transfers_once() -> Result<()> {
    for stop in [false, true] {
        let (api, remote) = fixture().await;
        let tmp = tempfile::tempdir()?;
        let engine = LocalEngine::unavailable(tmp.path())?;
        let state = &engine.0.downloads;
        assert_eq!(engine.active_download_count(), Some(0));
        assert!(state.state.get().is_none());
        {
            let _permit = state.admission.lock().await;
            assert_eq!(engine.active_download_count(), None);
        }
        let request = state.begin(api, &message("wait.gguf")).await?;
        tokio::time::timeout(Duration::from_secs(4), remote.waiting.notified()).await?;
        assert_eq!(engine.active_download_count(), Some(1));
        {
            let _guard = state.history()?;
            assert_eq!(engine.active_download_count(), None);
        }
        let id = request["id"].as_str().unwrap();
        if stop {
            engine.shutdown().await?
        } else {
            assert!(state.cancel(id).await?)
        }
        assert_eq!(settle(state).await["status"], "cancelled");
        assert_eq!(engine.active_download_count(), Some(0));
        assert!(!state.cancel(id).await?);
        assert_eq!(remote.calls.load(Ordering::Relaxed), 2);
        assert!(engine.installed()?.is_empty());
        assert_eq!(tmp.path().join("models/.downloads").read_dir()?.count(), 0);
    }
    Ok(())
}

#[test]
fn download_count_ignores_stale_history_without_a_live_transfer() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let state = &engine.0.downloads;
    state
        .history()?
        .jobs
        .push(json!({"id":"previous","status":"running"}));
    assert_eq!(engine.active_download_count(), Some(0));
    assert_eq!(state.history()?.jobs[0]["status"], "running");
    Ok(())
}

#[test]
fn catalog_requires_every_shard_exactly_one_model_and_at_most_one_projector() -> Result<()> {
    let base = "dir/Model-00001-of-00002.gguf";
    let tail = "dir/Model-00002-of-00002.gguf";
    let complete = json!({"sha":REV,"siblings":[part(base,b"GGUF"),part("also.gguf",b"GGUF"),
        part(tail,b"GGUF"),part("mmproj-v.gguf",b"GGUF"),part("mmproj-w.gguf",b"GGUF")]});
    let catalog = catalog::Catalog::parse(REPO, REV, &complete)?;
    let plan = catalog.plan(&catalog::selection(&json!([tail, base, "mmproj-v.gguf"]))?)?;
    assert_eq!(plan.projector, "mmproj-v.gguf");
    assert_eq!(plan.bytes, 12);
    for invalid in [
        json!([base]),
        json!([tail]),
        json!(["mmproj-v.gguf"]),
        json!([base, tail, "other.gguf"]),
        json!(["also.gguf", base, tail]),
        json!(["also.gguf", "mmproj-v.gguf", "mmproj-w.gguf"]),
    ] {
        assert!(catalog.plan(&catalog::selection(&invalid)?).is_err());
    }
    let sparse = json!({"sha":REV,"siblings":[part(base,b"GGUF")]});
    assert!(catalog::Catalog::parse(REPO, "main", &sparse)?
        .plan(&[base.to_owned()])
        .is_err());
    assert!(catalog::Catalog::parse(REPO, &"1".repeat(40), &complete).is_err());
    for path in [
        "/file.gguf",
        "../escape.gguf",
        "a/./b.gguf",
        "a/..//x.gguf",
        "COM2.gguf",
        "file.gguf:stream",
        "other.txt",
        "dir\\x.gguf",
        "con .gguf",
    ] {
        assert!(catalog::gguf(path).is_err(), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn unreadable_history_blocks_transfer_and_preserves_the_original() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("models/download-jobs.json");
    std::fs::create_dir(tmp.path().join("models"))?;
    std::fs::write(&file, "{")?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    assert!(!engine.library_snapshot()?["warning"]
        .as_str()
        .unwrap()
        .is_empty());
    let (http, remote) = fixture().await;
    assert!(engine
        .0
        .downloads
        .begin(http, &message("wait.gguf"))
        .await
        .is_err());
    assert_eq!(remote.calls.load(Ordering::Relaxed), 0);
    assert_eq!(std::fs::read_to_string(&file)?, "{");
    Ok(())
}

#[tokio::test]
async fn an_incomplete_or_substituted_managed_set_cannot_be_selected_or_withdrawn() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store(tmp.path().canonicalize()?.join("models"));
    let files = [
        "A-00001-of-00002.gguf",
        "A-00002-of-00002.gguf",
        "mmproj.gguf",
    ]
    .map(str::to_string);
    let id = library::download_id(REPO, REV, &files);
    let source = json!({"repo":REPO,"revision":REV,"paths":files,"projector":"mmproj.gguf"});
    let stage = store.begin(&id, 24)?;
    for file in &files {
        std::fs::write(stage.path().join(file), b"GGUFdata")?;
    }
    store.publish(stage, &id, &source)?;
    let model_dir = store.0.join("user/huggingface").join(&id);
    let engine = LocalEngine::unavailable(tmp.path())?;
    assert_eq!(engine.installed()?.len(), 1);
    let saved = tmp.path().join("original");
    for file in &files {
        let part = model_dir.join(file);
        std::fs::rename(&part, &saved)?;
        assert!(engine.installed()?.is_empty());
        std::fs::write(&part, b"GGUFedit")?;
        assert!(LocalEngine::unavailable(tmp.path())?
            .installed()?
            .is_empty());
        assert!(store
            .remove(&id, &source, || panic!("changed download"))
            .is_err());
        assert_eq!(std::fs::read(&part)?, b"GGUFedit");
        std::fs::remove_file(&part)?;
        std::fs::rename(&saved, &part)?;
        assert!(store.committed(&id, &source));
    }
    store.remove(&id, &source, || Ok(()))?;
    assert!(!model_dir.exists());
    Ok(())
}

#[tokio::test]
async fn a_conflicting_installer_cannot_be_overwritten() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store(root.path().canonicalize()?.join("models"));
    let paths = vec!["file.gguf".to_string()];
    let id = library::download_id(REPO, REV, &paths);
    let stage = store.begin(&id, 8)?;
    std::fs::write(stage.path().join("file.gguf"), b"GGUFtest")?;
    let target = store.0.join("user/huggingface").join(&id);
    std::fs::create_dir(&target)?;
    let source = json!({"paths":paths,"repo":REPO,"revision":REV,"projector":""});
    assert!(store.publish(stage, &id, &source).is_err());
    assert_eq!(target.read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn interrupted_stage_recovery_handles_only_exact_owned_parts() -> Result<()> {
    use std::io::Write;
    for mode in ["partial", "replaced", "extra", "published", "symlink"] {
        let tmp = tempfile::tempdir()?;
        let store = Store(tmp.path().canonicalize()?.join("models"));
        let paths = vec!["sub/one.gguf".to_owned()];
        let id = library::download_id(REPO, REV, &paths);
        let stage = store.begin(&id, 8)?;
        let base = stage.path().to_owned();
        let part = catalog::Part {
            path: paths[0].clone(),
            bytes: 8,
            sha256: String::new(),
            projector: false,
        };
        let info = storage::incomplete::prepare(&base, &[part])?;
        let job = json!({"id":"download_fixture","request_id":"offline",
            "status":"running","target":id,"repo":REPO,"revision":REV,"paths":paths,
            "total_bytes":8,"native_stage":info});
        store.save(&json!({"jobs":[job],"revision":1}))?;
        let sibling = base.parent().unwrap().join("transfer-sibling");
        let old = base.parent().unwrap().join("download_fixture");
        std::fs::create_dir(&sibling)?;
        std::fs::create_dir(&old)?;
        std::fs::write(sibling.join("private"), b"keep")?;
        std::fs::write(old.join("preserve"), b"old")?;
        let file = base.join(&paths[0]);
        let mut fd = storage::incomplete::writer(
            &base,
            &paths[0],
            info["files"][&paths[0]]["id"].as_str().unwrap(),
        )?;
        fd.write_all(if mode == "published" {
            b"GGUFtest"
        } else {
            b"GGU"
        })?;
        fd.sync_all()?;
        drop(fd);
        let _ = stage.keep();
        match mode {
            "replaced" => {
                std::fs::rename(&file, tmp.path().join("saved"))?;
                std::fs::write(&file, b"GGU")?;
            }
            "extra" => {
                std::fs::write(base.join("notes"), b"user")?;
            }
            "symlink" => {
                #[cfg(unix)]
                {
                    std::fs::remove_file(&file)?;
                    std::os::unix::fs::symlink(sibling.join("private"), &file)?;
                }
                #[cfg(not(unix))]
                {
                    continue;
                }
            }
            "published" => store.finish_stage(
                &job,
                std::collections::BTreeMap::from([(
                    paths[0].clone(),
                    library::Stamp::file(&file)?,
                )]),
            )?,
            _ => (),
        }
        let state = History::load(&store).snapshot();
        let public = &state["jobs"][0];
        assert_eq!(
            public["status"],
            if mode == "published" {
                "done"
            } else {
                "interrupted"
            }
        );
        assert!(public.get("native_stage").is_none());
        assert_eq!(std::fs::read(sibling.join("private"))?, b"keep");
        assert_eq!(std::fs::read(old.join("preserve"))?, b"old");
        if matches!(mode, "published" | "partial") {
            assert!(!base.exists());
            assert!(store.load()?.unwrap()["jobs"][0]
                .get("native_stage")
                .is_none());
            assert_eq!(state["warning"], "");
        } else {
            assert!(file.exists());
            assert!(state["warning"].as_str().unwrap().contains("needs review"));
            assert_eq!(
                History::load(&store).snapshot()["warning"],
                state["warning"]
            );
        }
        if mode == "published" {
            assert!(store.committed(&id, &history::manifest(&job)));
        }
    }
    Ok(())
}

#[test]
fn persisted_errors_never_return_download_links_or_unknown_job_fields() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store(tmp.path().canonicalize()?.join("models"));
    store.save(
        &json!({"jobs":[{"id":"earlier","repo":REPO,"status":"failed",
        "error":"https://example.invalid/private-query","auth":"private-token"}],"revision":1}),
    )?;
    let view = History::load(&store).snapshot();
    assert_eq!(view["jobs"][0]["status"], "failed");
    assert!(!view.to_string().contains("private"));
    Ok(())
}
