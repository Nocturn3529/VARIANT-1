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
    let served = Helper::start(vec![Json(
        json!({"data":[{"id":MODEL,"context_length":12345}]}),
    )
    .into_response()])
    .await;
    let mut profile = access
        .authenticate(&account.settings, &live.default, request, "only-chat")
        .unwrap();
    assert_eq!(profile.url(), format!("{BASE}/chat/completions"));
    profile.base_url = served.base.clone();
    profile.url = format!("{}/chat/completions", served.base);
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
    served.check_authorized(&["/v1/models"], AUTH);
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
    let models = check.fetch().await;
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
