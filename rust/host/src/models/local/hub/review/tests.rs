use super::super::Downloads;
use super::*;
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Router,
};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

const REPO: &str = "fixture/repo";
const REV: &str = "1234567890abcdef1234567890abcdef12345678";
const FILE: &str = "primary.gguf";
const PROJECTOR: &str = "mmproj.gguf";

#[derive(Default)]
struct Service {
    requests: Mutex<Vec<(String, bool)>>,
    revoked: AtomicBool,
    revoke_after_part: AtomicBool,
    waiting: tokio::sync::Notify,
}

fn part(path: &str, data: &[u8]) -> Value {
    json!({"rfilename":path,"size":data.len(),"lfs":{"sha256":format!("{:x}",Sha256::digest(data))}})
}

async fn respond(State(state): State<Arc<Service>>, request: Request) -> Response {
    let path = request.uri().path();
    let auth = request.headers().get("authorization");
    if auth.is_some_and(|value| value != "Bearer synthetic-reviewed") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state
        .requests
        .lock()
        .unwrap()
        .push((path.to_string(), auth.is_some()));
    if path == "/api/models" {
        return axum::Json(json!([{"id":REPO}])).into_response();
    }
    if path == format!("/api/models/{REPO}/revision/main")
        || path == format!("/api/models/{REPO}/revision/{REV}")
    {
        return axum::Json(json!({"sha":REV,"id":REPO,"siblings":[
            part(FILE,b"GGUFmodel"), part(PROJECTOR,b"GGUFproj"), part("wait.gguf",b"GGUFwait")
        ]}))
        .into_response();
    }
    match path.strip_prefix(&format!("/{REPO}/resolve/{REV}/")) {
        Some(FILE) => {
            if state.revoke_after_part.load(Ordering::SeqCst) {
                state.revoked.store(true, Ordering::SeqCst);
            }
            "GGUFmodel".into_response()
        }
        Some(PROJECTOR) => "GGUFproj".into_response(),
        Some("wait.gguf") => {
            state.waiting.notify_one();
            std::future::pending().await
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn fixture() -> (std::net::SocketAddr, Arc<Service>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Service::default());
    let app = Router::new().fallback(respond).with_state(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, state)
}

fn reviewed(socket: &(std::net::SocketAddr, Arc<Service>), saved: bool, manifest: Value) -> Hub {
    let mut api = Hub::new(None).unwrap().fixture(socket.0);
    let state = socket.1.clone();
    let lookup: Arc<dyn Fn() -> Result<String> + Send + Sync> = Arc::new(move || {
        ensure!(!state.revoked.load(Ordering::SeqCst), "revoked");
        Ok("synthetic-reviewed".to_string())
    });
    api.review = Some(Review {
        manifest,
        admit: Arc::new(|| Ok(())),
        lookup: saved.then_some(lookup),
    });
    api
}

fn selection(paths: &[&str]) -> Value {
    json!({"repo":REPO,"revision":REV,"paths":paths,"request_id":"approval"})
}

async fn settled(downloads: &Downloads) -> Result<Value> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let job = downloads.history().unwrap().snapshot()["jobs"][0].clone();
                if job["status"] != "running" {
                    return job;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await?,
    )
}

#[tokio::test]
async fn reviewed_actions_use_only_their_individually_chosen_credential() -> Result<()> {
    let socket = fixture().await;
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let api = reviewed(&socket, false, Value::Null);
    assert_eq!(api.search("fixture", 1).await?["items"][0]["repo"], REPO);
    let api = reviewed(&socket, true, Value::Null);
    let listing = serde_json::to_value(api.files(REPO, "main").await?)?;
    let action = selection(&[PROJECTOR, FILE]);
    let manifest = LocalEngine::hub_manifest(&listing, &action)?;
    assert_eq!(manifest["total_bytes"], 17);
    assert_eq!(manifest["files"][0]["path"], PROJECTOR);
    assert_eq!(manifest["files"][0]["projector"], true);
    let downloads = &engine.0.downloads;
    let api = reviewed(&socket, false, manifest.clone());
    let job = downloads.begin(api, &action).await?;
    assert_eq!(job["request_id"], "approval");
    assert_eq!(job["status"], "running");
    assert_eq!(job["revision"], REV);
    assert_eq!(settled(downloads).await?["status"], "done");
    assert_eq!(engine.status()["model"], "");
    let api = reviewed(&socket, true, manifest);
    assert!(downloads.begin(api, &action).await.is_err());
    let requests = socket.1.requests.lock().unwrap();
    assert_eq!(
        requests.iter().map(|item| item.1).collect::<Vec<_>>(),
        [false, true, false, false, false]
    );
    assert_eq!(requests[2].0, format!("/api/models/{REPO}/revision/{REV}"));
    Ok(())
}

#[tokio::test]
async fn changed_metadata_or_stale_approval_cannot_reserve_a_job() -> Result<()> {
    let socket = fixture().await;
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let api = reviewed(&socket, false, Value::Null);
    let listing = serde_json::to_value(api.files(REPO, "main").await?)?;
    let action = selection(&[FILE]);
    let manifest = LocalEngine::hub_manifest(&listing, &action)?;
    let downloads = &engine.0.downloads;
    for (key, value) in [
        ("bytes", json!(8)),
        ("projector", json!(true)),
        ("sha256", json!("")),
        ("path", json!("elsewhere.gguf")),
    ] {
        let mut changed = manifest.clone();
        changed["files"][0][key] = value;
        assert!(downloads
            .begin(reviewed(&socket, false, changed), &action)
            .await
            .is_err());
    }
    let mut stale = reviewed(&socket, true, manifest.clone());
    stale.review.as_mut().unwrap().admit = Arc::new(|| anyhow::bail!("changed"));
    assert!(downloads.begin(stale, &action).await.is_err());
    socket.1.revoked.store(true, Ordering::SeqCst);
    assert!(downloads
        .begin(reviewed(&socket, true, manifest), &action)
        .await
        .is_err());
    let requests = socket.1.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(requests
        .iter()
        .all(|(path, key)| !key && path.starts_with("/api/models/")));
    assert!(downloads.history()?.jobs.is_empty());
    Ok(())
}

#[tokio::test]
async fn revocation_between_parts_never_downgrades_or_publishes() -> Result<()> {
    let socket = fixture().await;
    socket.1.revoke_after_part.store(true, Ordering::SeqCst);
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let api = reviewed(&socket, false, Value::Null);
    let listing = serde_json::to_value(api.files(REPO, "main").await?)?;
    let action = selection(&[PROJECTOR, FILE]);
    let manifest = LocalEngine::hub_manifest(&listing, &action)?;
    let downloads = &engine.0.downloads;
    downloads
        .begin(reviewed(&socket, true, manifest), &action)
        .await?;
    assert_eq!(settled(downloads).await?["status"], "failed");
    assert!(engine.installed()?.is_empty());
    let requests = socket.1.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].1 && requests[2].1 && requests[2].0.ends_with(FILE));
    assert!(
        !std::fs::read_to_string(tmp.path().join("models/download-jobs.json"))?
            .contains("synthetic-reviewed")
    );
    Ok(())
}

#[tokio::test]
async fn cancellation_is_limited_to_a_live_job() -> Result<()> {
    let socket = fixture().await;
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let api = reviewed(&socket, false, Value::Null);
    let listing = serde_json::to_value(api.files(REPO, "main").await?)?;
    let action = selection(&["wait.gguf"]);
    let manifest = LocalEngine::hub_manifest(&listing, &action)?;
    let job = engine
        .0
        .downloads
        .begin(reviewed(&socket, false, manifest), &action)
        .await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(4),
        socket.1.waiting.notified(),
    )
    .await?;
    let id = job["id"].as_str().unwrap();
    assert!(!engine.hub_job_active("other")?);
    assert!(engine.hub_job_active(id)?);
    assert_eq!(engine.cancel_download(id).await?, json!({"cancelled":true}));
    assert!(!engine.hub_job_active(id)?);
    assert!(engine.installed()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_review_uses_no_key_for_an_external_hop_or_a_return_to_the_original_origin() -> Result<()>
{
    use reqwest::{header::AUTHORIZATION, Url};
    let socket = fixture().await;
    let api = reviewed(&socket, true, Value::Null);
    let origin = Url::parse(&format!("http://{}/file", socket.0))?;
    let approved = api.request(origin.clone(), false, true).await?.build()?;
    assert!(approved.headers()[AUTHORIZATION].is_sensitive());
    socket.1.revoked.store(true, Ordering::SeqCst);
    let cdn = Url::parse("https://cdn-lfs.hf.co/demo")?;
    for (url, original) in [(cdn, true), (origin.clone(), false)] {
        assert!(!api
            .request(url, false, original)
            .await?
            .build()?
            .headers()
            .contains_key(AUTHORIZATION));
    }
    assert!(api.request(origin, false, true).await.is_err());
    assert!(socket.1.requests.lock().unwrap().is_empty());
    Ok(())
}
