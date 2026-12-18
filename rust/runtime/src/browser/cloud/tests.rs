use super::*;
use serde_json::json;
use std::fs;
use std::net::SocketAddr;
use std::sync::Mutex;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

const TOKEN: &str = "synthetic-fixture-key";
const SIGNED: &str = "synthetic-signed-cdp";
const FILE: &str = "cloud-lease.json";

fn python_transition(root: &Path, step: &str) {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = std::process::Command::new(python);
    child.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .args(["-IB", "-X", "utf8", "-c", r#"
import asyncio, sys
from pathlib import Path
from types import SimpleNamespace
import httpx
sys.path.insert(0, sys.argv[1])
from browser_fabric.cloud import CloudBrowserLease

async def resolve(name, origin):
    assert name == "browserbase" and origin == "https://api.browserbase.com"
    return SimpleNamespace(secret="synthetic-fixture-key", base_url=origin)

calls = []
def reply(request):
    calls.append((request.method, request.url.path))
    if sys.argv[2] == "open":
        return httpx.Response(200, json={"id":"exact", "projectId":"project", "connectUrl":"wss://fixture.browserbase.com/cdp"})
    if sys.argv[2] == "interrupt":
        raise httpx.ReadTimeout("lost response")
    return httpx.Response(200, json={"id":"exact", "status":"completed", "projectId":"project"})

def client(**kw):
    return httpx.AsyncClient(transport=httpx.MockTransport(reply), **kw)

lease = CloudBrowserLease({"cloud_provider":"browserbase","project_id":"project"}, str(Path.cwd()), resolve, client_factory=client)
if sys.argv[2] == "open":
    assert asyncio.run(lease.connect()) == "wss://fixture.browserbase.com/cdp"
    assert calls == [("POST", "/v1/sessions")]
elif sys.argv[2] == "interrupt":
    try:
        asyncio.run(lease.close())
    except httpx.ReadTimeout:
        pass
    assert calls == [("POST", "/v1/sessions/exact")]
else:
    asyncio.run(lease.close())
    assert calls == [("GET", "/v1/sessions/exact")]
"#])
        .arg(backend)
        .arg(step)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires the backend Python environment with httpx"]
async fn python_and_rust_recover_each_others_unconfirmed_browser_release() {
    let directory = tempdir().unwrap();
    let root = directory.path();
    python_transition(root, "open");
    let server = Server::new(vec![
        String::new(),
        response(200,json!({"id":"exact","projectId":"project","connectUrl":"wss://fixture.browserbase.com/cdp"})),
        response(404, ""),
    ]).await;
    let mut first = server.lease(root, "browserbase");
    assert!(first.close().await.is_err());
    assert_eq!(saved(root)["state"], "unknown");
    python_transition(root, "verify");
    assert_eq!(saved(root)["state"], "closed");
    let mut second = server.lease(root, "browserbase");
    second.connect(&Cancellation::default()).await.unwrap();
    python_transition(root, "interrupt");
    assert_eq!(saved(root)["state"], "unknown");
    server.lease(root, "browserbase").close().await.unwrap();
    assert_eq!(saved(root)["state"], "closed");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].starts_with("POST /v1/sessions/exact "));
    assert!(requests[1].starts_with("POST /v1/sessions "));
    assert!(requests[2].starts_with("GET /v1/sessions/exact "));
}

struct Server {
    address: SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
    notified: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn new(script: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let received = seen.clone();
        let notified = Arc::new(Notify::new());
        let waiting = notified.clone();
        let task = tokio::spawn(async move {
            let mut steps = script.into_iter();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let count = socket.read(&mut chunk).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..count]);
                    assert!(request.len() < 32768);
                    let Some(index) = request.windows(4).position(|q| q == b"\r\n\r\n") else {
                        continue;
                    };
                    let size = String::from_utf8_lossy(&request[..index])
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap_or("0")
                        .parse::<usize>()
                        .unwrap();
                    if request.len() >= index + 4 + size {
                        break;
                    }
                }
                received
                    .lock()
                    .unwrap()
                    .push(String::from_utf8(request).unwrap());
                waiting.notify_one();
                let response = steps.next().unwrap_or_default();
                if response == "hold" {
                    let _ = socket.read(&mut chunk).await;
                } else {
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            }
        });
        Self {
            address,
            seen,
            notified,
            task,
        }
    }

    fn lease(&self, root: &Path, provider: &str) -> CloudLease {
        self.with_key(root, provider, TOKEN, "project")
    }

    fn with_key(&self, root: &Path, provider: &str, key: &str, project: &str) -> CloudLease {
        let expected = provider.to_owned();
        let key = key.to_owned();
        let resolver: CredentialLookup = Arc::new(move |name, origin| {
            assert_eq!(name, expected);
            assert_eq!(
                origin,
                match name {
                    "browserbase" => "https://api.browserbase.com",
                    "browser-use" => "https://api.browser-use.com",
                    "firecrawl" => "https://api.firecrawl.dev",
                    _ => panic!(),
                }
            );
            Ok(Some(key.clone()))
        });
        let mut lease = CloudLease::open(root, &json!({"mode":"cloud", "cloud_provider":provider, "project_id":project, "base_url":"http://untrusted.invalid"}), resolver).unwrap();
        lease.fixture = Some(self.address);
        lease
    }

    fn requests(&self) -> Vec<String> {
        assert!(!self.task.is_finished());
        self.seen.lock().unwrap().clone()
    }
}

fn response(status: u16, body: impl ToString) -> String {
    let body = body.to_string();
    format!("HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len())
}

fn saved(root: &Path) -> Value {
    let text = fs::read_to_string(root.join(FILE)).unwrap();
    for secret in [TOKEN, SIGNED, "wss://", "project"] {
        assert!(!text.contains(secret));
    }
    serde_json::from_str(&text).unwrap()
}

fn assert_request(raw: &str, method: &str, path: &str, header: &str, body: Value) {
    let (head, data) = raw.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        head.lines().next().unwrap(),
        format!("{method} {path} HTTP/1.1")
    );
    assert!(head.lines().any(|h| h.eq_ignore_ascii_case(header)));
    assert_eq!(head.matches(TOKEN).count(), 1);
    assert!(!raw.contains(SIGNED));
    if body.is_null() {
        assert!(data.is_empty())
    } else {
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), body);
    }
}

#[tokio::test]
async fn exact_provider_contract_and_owned_reconnect_after_restart() {
    for (provider, path, header, field, endpoint, create, method, release) in [
        (
            "browserbase",
            "/v1/sessions",
            "X-BB-API-Key",
            "connectUrl",
            "connect.browserbase.com",
            json!({"projectId":"project","keepAlive":false}),
            "POST",
            json!({"projectId":"project","status":"REQUEST_RELEASE"}),
        ),
        (
            "browser-use",
            "/api/v3/browsers",
            "X-Browser-Use-API-Key",
            "cdpUrl",
            "cdp.browser-use.com",
            json!({}),
            "PATCH",
            json!({"action":"stop"}),
        ),
        (
            "firecrawl",
            "/v2/interact",
            "Authorization",
            "cdpUrl",
            "connect.firecrawl.dev",
            json!({"ttl":3600}),
            "DELETE",
            Value::Null,
        ),
    ] {
        let root = tempdir().unwrap();
        let root = root.path();
        let signed = format!("wss://{endpoint}/cdp?token={SIGNED}");
        let session = json!({"id":"session-1",field:&signed,"status":"RUNNING"});
        let probe = if provider == "firecrawl" {
            json!({"sessions":[{"id":"other"},session.clone()]})
        } else {
            session.clone()
        };
        let released = if provider == "firecrawl" {
            json!({"success":true})
        } else {
            json!({"id":"session-1","status":"COMPLETED"})
        };
        let server = Server::new(vec![
            response(201, session),
            response(200, probe),
            response(200, released),
        ])
        .await;
        let cancel = Cancellation::default();
        let mut lease = server.lease(root, provider);
        assert_eq!(lease.connect(&cancel).await.unwrap(), signed);
        let active = saved(root);
        assert_eq!(active["state"], "active");
        assert_eq!(active["id"], "session-1");
        assert!(active["proof"].is_string());
        drop(lease);
        let mut resumed = server.lease(root, provider);
        assert_eq!(resumed.connect(&cancel).await.unwrap(), signed);
        resumed.close().await.unwrap();
        server.lease(root, provider).close().await.unwrap();
        assert_eq!(saved(root)["state"], "closed");
        let detail = format!("{path}/session-1");
        let header = if provider == "firecrawl" {
            format!("{header}: Bearer {TOKEN}")
        } else {
            format!("{header}: {TOKEN}")
        };
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert_request(&requests[0], "POST", path, &header, create);
        assert_request(
            &requests[1],
            "GET",
            if provider == "firecrawl" {
                path
            } else {
                &detail
            },
            &header,
            Value::Null,
        );
        assert_request(&requests[2], method, &detail, &header, release);
    }
}

fn created() -> String {
    response(
        200,
        json!({"id":"owned","cdpUrl":format!("wss://cdp.browser-use.com/connect?sig={SIGNED}")}),
    )
}

fn legacy(root: &Path, provider: &str) {
    fs::write(
        root.join(FILE),
        json!({"provider":provider,"state":"active","id":"known"}).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn interrupted_creation_fences_cancel_drop_and_restart_without_replay() {
    let root = tempdir().unwrap();
    let root = root.path();
    let server = Server::new(vec!["hold".into()]).await;
    let cancel = Cancellation::default();
    let mut lease = server.lease(root, "browser-use");
    cancel.cancel();
    assert!(lease.connect(&cancel).await.is_err());
    assert!(!root.join(FILE).exists());
    let cancel = Cancellation::default();
    let signal = async {
        server.notified.notified().await;
        assert_eq!(saved(root)["state"], "creating");
        cancel.cancel();
    };
    let (result, _) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(lease.connect(&cancel), signal)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert_eq!(saved(root)["state"], "unknown");
    for state in ["unknown", "creating"] {
        fs::write(
            root.join(FILE),
            json!({"provider":"browser-use","state":state}).to_string(),
        )
        .unwrap();
        let mut recovered = server.lease(root, "browser-use");
        let error = recovered
            .connect(&Cancellation::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("interrupted"));
        assert!(recovered.close().await.is_err());
    }
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn ambiguous_creation_fences_redirects_malformed_or_untrusted_receipts() {
    let redirect = Server::new(vec![]).await;
    let frames = [
        String::new(),
        response(500,format!("secret={TOKEN}&sig={SIGNED}")),
        response(200,json!({"id":TOKEN})),
        response(200,json!({"id":"../other"})),
        response(200,json!({"id":"other%2fsession"})),
        response(200,json!({"id":"owned","success":false})),
        response(200,r#"{"id":"one","id":"two"}"#),
        response(200,"broken"),
        "HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n".into(),
        format!("HTTP/1.1 307 Redirect\r\nLocation: http://{}/steal?key={TOKEN}\r\nContent-Length: 0\r\n\r\n",redirect.address),
    ];
    for frame in frames {
        let root = tempdir().unwrap();
        let root = root.path();
        let server = Server::new(vec![frame]).await;
        let mut lease = server.lease(root, "browser-use");
        let error = lease.connect(&Cancellation::default()).await.unwrap_err();
        assert!(!format!("{error:#}").contains(TOKEN));
        assert!(!format!("{error:#}").contains(SIGNED));
        assert_eq!(
            saved(root),
            json!({"provider":"browser-use","state":"unknown"})
        );
        let mut again = server.lease(root, "browser-use");
        assert!(again.connect(&Cancellation::default()).await.is_err());
        assert_eq!(server.requests().len(), 1);
    }
    assert!(redirect.requests().is_empty());
}

#[tokio::test]
async fn release_never_repeated_after_lost_reply_even_on_restart() {
    let root = tempdir().unwrap();
    let root = root.path();
    let server = Server::new(vec![created(), String::new(), created(), response(404, "")]).await;
    let mut lease = server.lease(root, "browser-use");
    lease.connect(&Cancellation::default()).await.unwrap();
    assert!(lease.close().await.is_err());
    let uncertain = saved(root);
    assert_eq!(uncertain["state"], "unknown");
    assert_eq!(uncertain["id"], "owned");
    assert!(uncertain["proof"].is_string());
    drop(lease);
    let mut resumed = server.lease(root, "browser-use");
    assert!(resumed.connect(&Cancellation::default()).await.is_err());
    assert_eq!(saved(root), uncertain);
    resumed.close().await.unwrap();
    resumed.close().await.unwrap();
    assert_eq!(saved(root)["state"], "closed");
    let requests = server.requests();
    let actions: Vec<_> = requests
        .iter()
        .map(|line| line.lines().next().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "POST /api/v3/browsers HTTP/1.1",
            "PATCH /api/v3/browsers/owned HTTP/1.1",
            "GET /api/v3/browsers/owned HTTP/1.1",
            "GET /api/v3/browsers/owned HTTP/1.1"
        ]
    );
}

#[tokio::test]
async fn release_requires_positive_confirmation_and_same_id() {
    for frame in [
        response(202, ""),
        response(200, json!({"id":"owned","status":"active"})),
        response(200, json!({"id":"other","status":"stopped"})),
        response(200, json!({"success":false})),
        response(503, SIGNED),
    ] {
        let root = tempdir().unwrap();
        let root = root.path();
        let server = Server::new(vec![
            created(),
            frame,
            created(),
            response(200, json!({"id":"owned","status":"stopped"})),
        ])
        .await;
        let mut lease = server.lease(root, "browser-use");
        lease.connect(&Cancellation::default()).await.unwrap();
        assert!(lease.close().await.is_err());
        assert_eq!(saved(root)["state"], "unknown");
        if server.requests().len() == 2 {
            assert!(lease.close().await.is_err());
        }
        lease.close().await.unwrap();
        assert_eq!(saved(root)["state"], "closed");
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|line| line.starts_with("PATCH "))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn legacy_browserbase_revalidates_exact_session_and_project_before_release() {
    let root = tempdir().unwrap();
    let root = root.path();
    legacy(root, "browserbase");
    let original = saved(root);
    let server = Server::new(vec![
        response(404, ""),
        response(
            200,
            json!({"id":"other","projectId":"project","status":"running"}),
        ),
        response(200, json!({"id":"known","status":"running"})),
        response(
            200,
            json!({"id":"known","projectId":"foreign","status":"running"}),
        ),
        response(
            200,
            json!({"id":"known","projectId":"project","status":"running"}),
        ),
        response(204, ""),
    ])
    .await;
    let mut lease = server.lease(root, "browserbase");
    assert!(lease.connect(&Cancellation::default()).await.is_err());
    for _ in 0..3 {
        assert!(lease.close().await.is_err());
        assert_eq!(saved(root), original);
    }
    lease.close().await.unwrap();
    assert_eq!(saved(root)["state"], "closed");
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests[..5]
        .iter()
        .all(|r| r.starts_with("GET /v1/sessions/known ")));
    assert!(requests[5].starts_with("POST /v1/sessions/known "));
}

#[tokio::test]
async fn legacy_firecrawl_listing_never_adopts_an_arbitrary_or_duplicate_session() {
    let root = tempdir().unwrap();
    let root = root.path();
    legacy(root, "firecrawl");
    let endpoint = "wss://driver.firecrawl.dev/session";
    let known = json!({"id":"known","cdpUrl":endpoint,"status":"active"});
    let server = Server::new(vec![
        response(200, json!({"sessions":[{"id":"other"}]})),
        response(200, json!({"sessions":[known,known]})),
        response(200, json!({"sessions":[{"id":"other"},known]})),
        response(200, json!({"success":true})),
    ])
    .await;
    let mut lease = server.lease(root, "firecrawl");
    let cancel = Cancellation::default();
    assert!(lease.connect(&cancel).await.is_err());
    assert!(lease.connect(&cancel).await.is_err());
    assert_eq!(lease.connect(&cancel).await.unwrap(), endpoint);
    assert!(saved(root)["proof"].is_string());
    lease.close().await.unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[..3]
        .iter()
        .all(|r| r.starts_with("GET /v2/interact ")));
    assert!(requests[3].starts_with("DELETE /v2/interact/known "));
}

#[tokio::test]
async fn ownership_binds_profile_project_and_original_credential_but_survives_relocation() {
    let root = tempdir().unwrap();
    let root = root.path();
    let before = root.join("profile-id");
    fs::create_dir(&before).unwrap();
    let server = Server::new(vec![
        response(
            200,
            json!({"id":"owned","connectUrl":"wss://connect.browserbase.com/browser"}),
        ),
        response(204, ""),
    ])
    .await;
    let mut lease = server.lease(&before, "browserbase");
    lease.connect(&Cancellation::default()).await.unwrap();
    drop(lease);
    let active = saved(&before);
    let copied = root.join("another-id");
    fs::create_dir(&copied).unwrap();
    fs::copy(before.join(FILE), copied.join(FILE)).unwrap();
    for mut changed in [
        server.lease(&copied, "browserbase"),
        server.with_key(&before, "browserbase", "rotated", "project"),
        server.with_key(&before, "browserbase", TOKEN, "other-project"),
    ] {
        assert!(changed.connect(&Cancellation::default()).await.is_err());
        assert!(changed.close().await.is_err());
    }
    assert_eq!(server.requests().len(), 1);
    assert_eq!(saved(&before), active);
    let moved = root.join("relocated/profile-id");
    fs::create_dir(moved.parent().unwrap()).unwrap();
    fs::rename(&before, &moved).unwrap();
    server.lease(&moved, "browserbase").close().await.unwrap();
    assert_eq!(saved(&moved)["state"], "closed");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn stale_handle_or_edited_receipt_cannot_release() {
    let root = tempdir().unwrap();
    let root = root.path();
    let server = Server::new(vec![created()]).await;
    let mut lease = server.lease(root, "browser-use");
    let mut stale = server.lease(root, "browser-use");
    let cancel = Cancellation::default();
    lease.connect(&cancel).await.unwrap();
    assert!(stale.connect(&cancel).await.is_err());
    assert!(stale.close().await.is_err());
    let mut receipt = saved(root);
    receipt["id"] = "changed".into();
    fs::write(root.join(FILE), receipt.to_string()).unwrap();
    assert!(lease.close().await.is_err());
    assert!(server.lease(root, "browser-use").close().await.is_err());
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn invalid_cdp_is_never_exposed_and_known_id_can_still_be_closed() {
    for destination in [
        "ws://driver.browser-use.com",
        "wss://browser-use.com.foreign.invalid",
        "wss://notbrowser-use.com",
        "wss://user:password@driver.browser-use.com",
        "wss://driver.browser-use.com:8080",
        "wss://driver.browser-use.com/foo#fragment",
        "wss://driver.browser-use.com\\@bad.invalid",
        "wss://127.0.0.1:443",
        "wss://driver.firecrawl.dev/",
        "wss://driver.browser-use.com/\n",
    ] {
        let root = tempdir().unwrap();
        let root = root.path();
        let server = Server::new(vec![
            response(
                200,
                json!({"id":"owned","cdpUrl":format!("{destination}?token={SIGNED}")}),
            ),
            response(204, ""),
        ])
        .await;
        let mut lease = server.lease(root, "browser-use");
        let error = lease.connect(&Cancellation::default()).await.unwrap_err();
        assert!(!format!("{error:#}").contains(SIGNED));
        assert_eq!(saved(root)["state"], "active");
        lease.close().await.unwrap();
        assert_eq!(server.requests().len(), 2);
    }
}

#[tokio::test]
async fn preflight_never_borrows_or_discloses_credentials_to_untrusted_options() {
    let root = tempdir().unwrap();
    let root = root.path();
    let lookup: CredentialLookup = Arc::new(|_, _| panic!());
    for selection in [
        json!({"cloud_provider":"browserbase"}),
        json!({"cloud_provider":"browserbase","project_id":"../not-allowed"}),
        json!({"cloud_provider":"custom"}),
        json!({"mode":"cdp","cloud_provider":"firecrawl"}),
    ] {
        assert!(CloudLease::open(root, &selection, lookup.clone()).is_err());
    }
    let selection = json!({"cloud_provider":"firecrawl"});
    let mut lease =
        CloudLease::open(root, &selection, Arc::new(|_, _| anyhow::bail!(TOKEN))).unwrap();
    let error = lease.connect(&Cancellation::default()).await.unwrap_err();
    assert!(!format!("{error:#}").contains(TOKEN));
    assert!(!root.join(FILE).exists());
    let server = Server::new(vec![]).await;
    let mut invalid = server.with_key(root, "firecrawl", "secret\r\nInjected: header", "project");
    assert!(invalid.connect(&Cancellation::default()).await.is_err());
    assert!(server.requests().is_empty());
    assert!(!root.join(FILE).exists());
}

#[tokio::test]
async fn correction_after_rejected_auth_and_replacement_only_on_proven_absence() {
    let root = tempdir().unwrap();
    let root = root.path();
    let server = Server::new(vec![
        response(401, TOKEN),
        created(),
        response(404, ""),
        response(
            200,
            json!({"id":"next","cdpUrl":"wss://driver.browser-use.com"}),
        ),
        response(204, ""),
    ])
    .await;
    let mut lease = server.with_key(root, "browser-use", "initial-key", "project");
    let cancel = Cancellation::default();
    let error = lease.connect(&cancel).await.unwrap_err();
    assert!(error.to_string().contains("401"));
    assert_eq!(saved(root)["state"], "closed");
    let mut corrected = server.lease(root, "browser-use");
    corrected.connect(&cancel).await.unwrap();
    corrected.connect(&cancel).await.unwrap();
    assert_eq!(saved(root)["id"], "next");
    corrected.close().await.unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert!(requests[2].starts_with("GET /api/v3/browsers/owned "));
    assert!(requests[3].starts_with("POST /api/v3/browsers "));
    assert!(requests[4].starts_with("PATCH /api/v3/browsers/next "));
}

#[test]
fn invalid_or_ambiguous_legacy_records_remain_unchanged() {
    let root = tempdir().unwrap();
    let root = root.path();
    let selection = json!({"cloud_provider":"firecrawl"});
    let lookup: CredentialLookup = Arc::new(|_, _| panic!());
    for value in [
        r#"{"provider":"browserbase","state":"active","id":"other"}"#.to_owned(),
        r#"{"state":"active","id":"no-provider"}"#.to_owned(),
        r#"{"provider":"firecrawl","state":"active","id":"../unsafe"}"#.to_owned(),
        r#"{"provider":"firecrawl","state":"active","id":"ok","proof":null}"#.to_owned(),
        r#"{"provider":"firecrawl","state":"closed","state":"unknown"}"#.to_owned(),
        r#"{"provider":"firecrawl","state":"unknown","id":"other"}"#.to_owned(),
        r#"{"provider":"firecrawl","state":"active","id":"x","cdpUrl":"forbidden"}"#.to_owned(),
        " ".repeat(8000),
    ] {
        fs::write(root.join(FILE), &value).unwrap();
        assert!(CloudLease::open(root, &selection, lookup.clone()).is_err());
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), value);
    }
    #[cfg(unix)]
    {
        let other = root.join("other");
        fs::remove_file(root.join(FILE)).unwrap();
        fs::write(&other, r#"{"provider":"firecrawl","state":"closed"}"#).unwrap();
        std::os::unix::fs::symlink(&other, root.join(FILE)).unwrap();
        assert!(CloudLease::open(root, &selection, lookup.clone()).is_err());
        fs::remove_file(root.join(FILE)).unwrap();
        fs::hard_link(&other, root.join(FILE)).unwrap();
        assert!(CloudLease::open(root, &selection, lookup).is_err());
    }
}
