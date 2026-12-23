use super::*;
use crate::credentials::CredentialStore;
use crate::models::{
    desktop::fixture::Helper,
    lmstudio::{BASE, PROVIDER},
    ChatClient, ChatOptions, ModelAccess, ModelCatalog,
};
use axum::{response::IntoResponse, Json};
use reqwest::header::AUTHORIZATION;
use std::{collections::BTreeMap, future::pending, path::PathBuf};
use tokio::sync::mpsc;

const MODEL: &str = "publisher/model:2";
const SECRET: &str = "synthetic-local-only";
const AUTH: &str = "Bearer synthetic-local-only";

struct Account {
    _dir: tempfile::TempDir,
    path: PathBuf,
    settings: Value,
}

impl Account {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(&path, b"offline").unwrap();
        let path = path.canonicalize().unwrap();
        let token = CredentialStore::open(&path).unwrap().seal(SECRET).unwrap();
        let settings = json!({"mode":"cloud","cloud":{
            "provider":PROVIDER,"model":MODEL,
            "credential_pools":{(PROVIDER):[{"id":"local-key","enabled":true,"base_url":BASE,"secret":token.encoded()}]},
            "credential_revisions":{(PROVIDER):9}
        },"action_surface":{"support_matrix":[{"profile":"trusted-local.v1","provider":PROVIDER,"status":"developer"}]}});
        Self {
            _dir: dir,
            path,
            settings,
        }
    }

    fn access(&self) -> ModelAccess {
        ModelAccess::open(&self.settings, &self.path).unwrap()
    }

    fn catalog(&self, access: Option<&ModelAccess>) -> ModelCatalog {
        let rows = BTreeMap::from([(
            PROVIDER.to_string(),
            vec![json!({"id":MODEL,"context_length":12345})],
        )]);
        ModelCatalog::with_discovered(&self.settings, access, &rows).unwrap()
    }
}

#[test]
fn saved_key_has_no_anonymous_or_generic_fallback() {
    let account = Account::new();
    let access = account.access();
    assert!(account.catalog(None).is_empty());
    assert_eq!(account.catalog(Some(&access)).len(), 1);
    assert!(!ModelAccess::permits_shared_key(
        &account.settings["cloud"],
        PROVIDER
    ));
    assert!(
        ModelAccess::builtin_discovery(&account.settings, Some(&account.path), PROVIDER).is_err()
    );
    assert!(Discovery::desktop(&account.settings, DesktopProvider::LmStudio).is_err());
    assert!(access.desktop_key_ready(&account.settings));
    assert!(access.desktop_discovery(&account.settings, 8).is_err());
    let mut changed = account.settings.clone();
    changed["cloud"]["credential_revisions"][PROVIDER] = 10.into();
    assert!(access.desktop_discovery(&changed, 10).is_err());
    for (field, value) in [
        ("enabled", json!(false)),
        ("status", json!("disabled")),
        ("status", json!("invalid")),
        ("base_url", json!("http://127.0.0.1:11434/v1")),
        ("base_url", json!("https://other.invalid/v1")),
        ("expires_at", json!(1)),
        ("cooldown_until", json!(99999999999_u64)),
    ] {
        let mut other = Account::new();
        other.settings["cloud"]["credential_pools"][PROVIDER][0][field] = value;
        let revoked = other.access();
        assert!(!revoked.desktop_key_ready(&other.settings));
        assert!(revoked.desktop_discovery(&other.settings, 9).is_err());
        assert!(other.catalog(Some(&revoked)).is_empty());
    }
    let mut other = Account::new();
    let mut key = other.settings["cloud"]["credential_pools"][PROVIDER][0].clone();
    key["id"] = "second".into();
    other.settings["cloud"]["credential_pools"][PROVIDER]
        .as_array_mut()
        .unwrap()
        .push(key);
    assert!(!other.access().desktop_key_ready(&other.settings));
}

#[tokio::test]
async fn discovery_consumes_the_reviewed_lease_and_revalidates_storage() {
    let account = Account::new();
    let access = account.access();
    let server = Helper::start(vec![Json(
        json!({"data":[{"id":MODEL,"context_length":12345}]}),
    )
    .into_response()])
    .await;
    let make = || {
        let mut check = access.desktop_discovery(&account.settings, 9).unwrap();
        assert_eq!(check.target, BASE);
        assert!(check.headers[AUTHORIZATION].is_sensitive());
        check.target = server.base.clone();
        check
    };
    let checked = make().fetch().await;
    assert_eq!(
        checked.details,
        vec![json!({"id":MODEL,"context_length":12345})]
    );
    let revoked = make();
    access.retire();
    assert!(revoked.fetch().await.models.is_none());
    let second = account.access();
    let mut lost = second.desktop_discovery(&account.settings, 9).unwrap();
    lost.target = server.base.clone();
    std::fs::remove_file(&account.path).unwrap();
    assert!(lost.fetch().await.models.is_none());
    server.check_authorized(&["/v1/models"], AUTH);
}

#[tokio::test]
async fn keyed_generation_is_bound_to_the_approved_route_and_rechecks_before_post() {
    let account = Account::new();
    let access = account.access();
    let live = account.catalog(Some(&access));
    let request = live.profile_for(&live.default).unwrap();
    assert!(request.needs_credential());
    assert!(request.clone().with_api_key(SECRET).is_err());
    let mut wrong = live.default.clone();
    wrong["model"] = "publisher/model:3".into();
    assert!(access
        .authenticate(&account.settings, &wrong, request.clone(), "only-chat")
        .is_err());
    let list = || Json(json!({"data":[{"id":MODEL,"context_length":12345}]})).into_response();
    let served = Helper::start(vec![list(), list()]).await;
    let mut check = access.desktop_discovery(&account.settings, 9).unwrap();
    check.target = served.base.clone();
    let (_, session) = check.fetch_reviewed().await;
    let session = session.unwrap();
    let mut profile = access
        .authenticate(&account.settings, &live.default, request, "only-chat")
        .unwrap();
    assert_eq!(profile.url(), format!("{BASE}/chat/completions"));
    profile.base_url = served.base.clone();
    profile.url = format!("{}/chat/completions", served.base);
    let profile = session.authorize(profile).unwrap();
    let make = || {
        profile
            .prepare(
                &[json!({"role":"user","content":"private-fixture"})],
                &ChatOptions::default(),
            )
            .unwrap()
    };
    let (tx, _rx) = mpsc::channel(8);
    let client = access.client().unwrap();
    let mut changed = make();
    assert!(changed.headers[AUTHORIZATION].is_sensitive());
    changed.headers.remove(AUTHORIZATION);
    assert!(matches!(
        client.stream(changed, tx.clone(), pending()).await,
        Err(ResponseError::Configuration)
    ));
    assert!(matches!(
        ChatClient::new()
            .unwrap()
            .stream(make(), tx.clone(), pending())
            .await,
        Err(ResponseError::Configuration)
    ));
    let duplicate = make();
    assert!(matches!(
        client
            .stream_checked(make(), tx.clone(), pending(), || Err(
                ResponseError::Configuration
            ))
            .await,
        Err(ResponseError::Configuration)
    ));
    assert!(matches!(
        client.stream(duplicate, tx, pending()).await,
        Err(ResponseError::Configuration)
    ));
    served.check_authorized(&["/v1/models", "/v1/models"], AUTH);
    assert!(!session.live());
}

#[tokio::test]
async fn one_operator_key_stays_with_listing_recheck_and_the_only_chat_post() {
    let account = Account::new();
    let access = account.access();
    let list = || {
        Json(json!({"object":"list","data":[{"id":MODEL,"context_length":65536}]})).into_response()
    };
    let answer=([("content-type","text/event-stream")],"data: {\"choices\":[{\"delta\":{\"content\":\"synthetic reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").into_response();
    let server = Helper::start(vec![list(), list(), answer]).await;
    let mut check = access.desktop_discovery(&account.settings, 9).unwrap();
    check.target = server.base.clone();
    let (models, session) = check.fetch_reviewed().await;
    let live = ModelCatalog::with_discovered(
        &account.settings,
        Some(&access),
        &BTreeMap::from([(PROVIDER.to_owned(), models.details)]),
    )
    .unwrap();
    assert_eq!(live.resolve(&live.default).unwrap().limit, Some(65536));
    let profile = live.profile_for(&live.default).unwrap();
    let mut authorized = access
        .authenticate(&account.settings, &live.default, profile, "current-chat")
        .unwrap();
    authorized.url = format!("{}/chat/completions", server.base);
    authorized.base_url = server.base.clone();
    let authorized = session.unwrap().authorize(authorized).unwrap();
    let make = || {
        authorized
            .prepare(
                &[json!({"role":"user","content":"hello"})],
                &ChatOptions::default(),
            )
            .unwrap()
    };
    let (tx, _rx) = mpsc::channel(8);
    let client = access.client().unwrap();
    let duplicate = make();
    let result = client.stream(make(), tx.clone(), pending()).await.unwrap();
    assert_eq!(result.text, "synthetic reply");
    assert!(matches!(
        client.stream(duplicate, tx, pending()).await,
        Err(ResponseError::Configuration)
    ));
    let posts = server.payloads(Some(AUTH));
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["model"], MODEL);
    assert_eq!(posts[0]["messages"][0]["content"], "hello");
    assert!(posts[0].get("reasoning").is_none());
    assert!(!posts[0].to_string().contains(SECRET));
}

#[tokio::test]
async fn closing_the_approved_listing_must_not_redisclose_the_saved_key() {
    let account = Account::new();
    let access = account.access();
    let list = || Json(json!({"data":[{"id":MODEL,"context_length":12345}]})).into_response();
    let mut closed = list();
    closed
        .headers_mut()
        .insert("connection", HeaderValue::from_static("close"));
    let server = Helper::start(vec![closed, list()]).await;
    let mut discovery = access.desktop_discovery(&account.settings, 9).unwrap();
    discovery.target = server.base.clone();
    let (models, session) = discovery.fetch_reviewed().await;
    assert!(session.is_none() && models.models.is_none() && models.details.is_empty());
    server.check_authorized(&["/v1/models"], AUTH);
}

fn listing() -> axum::response::Response {
    Json(json!({"data":[{"id":MODEL,"context_length":12345}]})).into_response()
}

fn authorized(account: &Account, access: &ModelAccess, server: &Helper, chat: &str) -> ChatProfile {
    let catalog = account.catalog(Some(access));
    let profile = catalog.profile_for(&catalog.default).unwrap();
    let mut profile = access
        .authenticate(&account.settings, &catalog.default, profile, chat)
        .unwrap();
    profile.base_url = server.base.clone();
    profile.url = format!("{}/chat/completions", server.base);
    profile
}

fn request(profile: &ChatProfile, text: &str) -> crate::models::PreparedChatRequest {
    profile
        .prepare(
            &[json!({"role":"user","content":text})],
            &ChatOptions::default(),
        )
        .unwrap()
}

async fn review(
    account: &Account,
    access: &ModelAccess,
    server: &Helper,
) -> crate::models::DesktopSession {
    let mut check = access.desktop_discovery(&account.settings, 9).unwrap();
    check.target = server.base.clone();
    check.fetch_reviewed().await.1.unwrap()
}

#[tokio::test]
async fn overlapping_chats_serialize_on_the_reviewed_socket_and_keep_their_replies() {
    let account = Account::new();
    let access = account.access();
    let answer = |text: &str| {
        let chunk = json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]});
        (
            [("content-type", "text/event-stream")],
            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        )
            .into_response()
    };
    let server = Helper::start(vec![
        listing(),
        listing(),
        answer("reply-a"),
        listing(),
        answer("reply-b"),
    ])
    .await;
    let session = review(&account, &access, &server).await;
    let make = |chat: &str| {
        request(
            &session
                .authorize(authorized(&account, &access, &server, chat))
                .unwrap(),
            chat,
        )
    };
    let (tx, _rx) = mpsc::channel(32);
    let client = access.client().unwrap();
    let (left, right) = tokio::join!(
        biased;
        client.stream(make("chat-a"), tx.clone(), pending()),
        client.stream(make("chat-b"), tx, pending()),
    );
    assert_eq!(left.unwrap().text, "reply-a");
    assert_eq!(right.unwrap().text, "reply-b");
    let posted = server.payloads(Some(AUTH));
    assert_eq!(posted.len(), 2);
    assert_eq!(posted[0]["messages"][0]["content"], "chat-a");
    assert_eq!(posted[1]["messages"][0]["content"], "chat-b");
    assert!(session.live());
}

#[tokio::test]
async fn session_rejects_a_different_origin_new_key_revision_or_unreviewed_model_details() {
    let mut account = Account::new();
    let access = account.access();
    let first = Helper::start(vec![listing()]).await;
    let other = Helper::start(vec![]).await;
    let session = review(&account, &access, &first).await;
    assert!(session
        .authorize(authorized(&account, &access, &other, "other"))
        .is_err());
    let mut altered = authorized(&account, &access, &first, "changed");
    altered.contract = DesktopProvider::LmStudio
        .profile(MODEL, &json!({"id":MODEL,"context_length":4096}))
        .unwrap()
        .contract;
    assert!(session.authorize(altered).is_err());
    let client = access.client().unwrap();
    let unreviewed = request(&authorized(&account, &access, &first, "unbound"), "private");
    let (tx, _rx) = mpsc::channel(8);
    assert!(matches!(
        client.stream(unreviewed, tx, pending()).await,
        Err(ResponseError::Configuration)
    ));
    account.settings["cloud"]["credential_revisions"][PROVIDER] = json!(10);
    let replacement = account.access();
    assert!(session
        .authorize(authorized(&account, &replacement, &first, "new-key"))
        .is_err());
    other.check(&[]);
    first.check_authorized(&["/v1/models"], AUTH);
}

#[tokio::test]
async fn revocation_while_waiting_never_reuses_the_saved_key() {
    let account = Account::new();
    let access = account.access();
    let server = Helper::start(vec![listing()]).await;
    let session = review(&account, &access, &server).await;
    let first = session
        .authorize(authorized(&account, &access, &server, "first"))
        .unwrap();
    let paused = session
        .acquire(first.grant.as_ref().unwrap())
        .await
        .unwrap();
    let profile = session
        .authorize(authorized(&account, &access, &server, "second"))
        .unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let client = access.client().unwrap();
    let mut waiting = Box::pin(client.stream(request(&profile, "private"), tx, pending()));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    session.revoke();
    let stopped = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap();
    assert!(matches!(stopped, Err(ResponseError::Configuration)));
    drop(paused);
    assert!(!session.live());
    server.check_authorized(&["/v1/models"], AUTH);
}

#[tokio::test]
async fn an_idle_disconnect_after_review_must_not_open_a_replacement_socket() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        time::timeout,
    };

    let account = Account::new();
    let access = account.access();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", server.local_addr().unwrap());
    let mut check = access.desktop_discovery(&account.settings, 9).unwrap();
    check.target = base.clone();
    let respond = async {
        let (stream, _) = server.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut head).await.unwrap(), 0);
            assert!(head.len() < 8192);
        }
        assert!(head.starts_with("GET /v1/models HTTP/1.1\r\n"));
        assert!(head
            .lines()
            .any(|line| line.eq_ignore_ascii_case(&format!("Authorization: {AUTH}"))));
        let data = json!({"data":[{"id":MODEL,"context_length":12345}]}).to_string();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
        reader
    };
    let ((_, session), connection) = timeout(Duration::from_secs(3), async {
        tokio::join!(check.fetch_reviewed(), respond)
    })
    .await
    .unwrap();
    let session = session.unwrap();
    assert!(session.live());
    drop(connection);
    let catalog = account.catalog(Some(&access));
    let mut profile = access
        .authenticate(
            &account.settings,
            &catalog.default,
            catalog.profile_for(&catalog.default).unwrap(),
            "private-chat",
        )
        .unwrap();
    profile.url = format!("{base}/chat/completions");
    profile.base_url = base;
    let bound = session.authorize(profile).unwrap();
    let ready = request(&bound, "local only");
    let (tx, _rx) = mpsc::channel(8);
    let client = access.client().unwrap();
    tokio::select! {
        biased;
        _ = server.accept() => panic!("unexpected new connection after an idle disconnect"),
        result = client.stream(ready, tx, pending()) => assert!(result.is_err()),
        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("lost connection didn't settle"),
    }
    assert!(!session.live());
    assert!(futures_util::poll!(Box::pin(server.accept())).is_pending());
}
