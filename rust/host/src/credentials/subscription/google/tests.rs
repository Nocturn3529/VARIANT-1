use super::*;
use crate::credentials::subscription::{inspect_token, principal, status};
use axum::{
    extract::OriginalUri,
    http::{HeaderMap, Method},
    Json, Router,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::time::{timeout, Duration};

pub(crate) const MODEL: &str = "gemini-synthetic";
pub(crate) const PROJECT: &str = "synthetic-project";
pub(crate) const ACCESS: &str = "synthetic-access-value";
pub(crate) const SECRET: &str = "fixture-client-secret";
const ID: &str = "123-test.apps.googleusercontent.com";
const REFRESH: &str = "synthetic-renew-value";

pub(crate) struct Fixture {
    _dir: tempfile::TempDir,
    pub(crate) key: PathBuf,
    pub(crate) file: PathBuf,
    pub(crate) source: Source,
    pub(crate) config: Value,
}

fn write_private(path: &Path, value: &str) {
    let mut file = OpenOptions::new()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(path)
        .unwrap();
    file.write_all(value.as_bytes()).unwrap();
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let key = root.join("fixture.key");
        let file = root.join("client.json");
        write_private(&key, &fernet::Fernet::generate_key());
        write_private(
            &file,
            &json!({"client_id":ID,"client_secret":SECRET}).to_string(),
        );
        let source = Source::read(&file).unwrap();
        let account = Account::open(PROVIDER, &key).unwrap();
        let project = account.store.seal(PROJECT).unwrap();
        let row = json!({"provider":PROVIDER,"token_type":"Bearer","auth_flow":FLOW,"managed_external":false,
            "client_id":ID,"subject":"ab".repeat(32),"workspace_models":[{"id":MODEL}],
            "google_project":project.encoded()});
        let tokens = oauth::Tokens {
            access_token: Zeroizing::new(ACCESS.into()),
            refresh_token: Zeroizing::new(REFRESH.into()),
            scope: oauth::SCOPES.into(),
            expires_at: now().unwrap() + 3600,
        };
        let account = account
            .google_change(&source, tokens, row)
            .unwrap()
            .finish(PROVIDER)
            .unwrap();
        let config = json!({"mode":"cloud","cloud":{"provider":PROVIDER,"oauth":{(PROVIDER):account},"credential_revisions":{(PROVIDER):4}},"action_surface":{"support_matrix":[]}});
        Self {
            _dir: dir,
            key,
            file,
            source,
            config,
        }
    }
}

#[test]
fn google_proof_covers_tokens_scope_project_client_and_model_grant() {
    let f = Fixture::new();
    let row = &f.config["cloud"]["oauth"][PROVIDER];
    let initial = principal(PROVIDER, row).unwrap();
    assert!(f.source.verifies(&f.key, row));
    let public = status(PROVIDER, row, now().unwrap()).to_string();
    for name in [PROJECT, ACCESS, REFRESH, SECRET, ID, MODEL, "fernet:"] {
        assert!(!public.contains(name));
    }
    for (field, value) in [
        (
            "scope",
            json!("https://www.googleapis.com/auth/cloud-platform"),
        ),
        ("access_token", row["refresh_token"].clone()),
        ("expires_at", json!(4102444801u64)),
        ("google_project", row["refresh_token"].clone()),
        ("client_id", json!("other.apps.googleusercontent.com")),
        ("subject", json!("ab".repeat(31))),
        ("native_login", json!("9a".repeat(32))),
        ("workspace_models", json!([{"id":"gemini-b"}])),
        ("listing_unavailable", json!(false)),
    ] {
        let mut candidate = row.clone();
        candidate[field] = value;
        assert!(!f.source.verifies(&f.key, &candidate));
        assert!(f
            .source
            .update_listing(&f.key, &mut candidate, &[])
            .is_err());
    }
    let mut updated = row.clone();
    f.source.update_listing(&f.key, &mut updated, &[]).unwrap();
    assert_eq!(updated["listing_unavailable"], true);
    assert!(f.source.verifies(&f.key, &updated));
    for id in [ACCESS, REFRESH, PROJECT, SECRET] {
        let before = updated.clone();
        assert!(f
            .source
            .update_listing(
                &f.key,
                &mut updated,
                &[json!({"id":format!("gemini-{id}")})]
            )
            .is_err());
        assert_eq!(updated, before);
    }
    f.source
        .update_listing(&f.key, &mut updated, &[json!({"id":"gemini-new"})])
        .unwrap();
    assert!(f.source.verifies(&f.key, &updated));
    assert_eq!(principal(PROVIDER, &updated).unwrap(), initial);
    assert!(updated.get("listing_unavailable").is_none());
    std::fs::write(&f.file, b"{}").unwrap();
    assert!(!f.source.verifies(&f.key, &updated));
}

#[tokio::test]
async fn google_pkce_sealed_login_rechecks_exact_project_on_refresh() -> Result<()> {
    let mut f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    f.source.client = oauth::Client::fixture(ID, SECRET, address)?;
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    let app=Router::new().fallback(move |method:Method,OriginalUri(uri):OriginalUri,headers:HeaderMap,body:String| {
        let log=log.clone();
        async move {
            let path=uri.path();
            let mut rows=log.lock().unwrap();
            rows.push(path.to_owned());
            let n=rows.len();
            if path=="/token" {
                assert!(headers.get("authorization").is_none());
                assert!(body.contains(SECRET));
                if n==1 {
                    assert!(body.contains("code_verifier="));
                    return Json(json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":85,"token_type":"Bearer"}));
                }
                assert!(body.contains(REFRESH));
                return Json(json!({"access_token":"replacement-token","expires_in":85,"token_type":"Bearer"}));
            }
            assert_eq!(headers["authorization"],if n>5 {"Bearer replacement-token"} else {"Bearer synthetic-access-value"});
            if path=="/oauth2/v1/userinfo" {
                assert_eq!(method,Method::GET);
                return Json(if n==13 {json!({"id":"other-user"})} else if n==17 {json!({})} else {json!({"id":"actor-123","email":"fixture@example.test","verified_email":true})});
            }
            assert_eq!(method,Method::POST);
            if path=="/v1internal:fetchAvailableModels" {
                return Json(json!({"models":{(MODEL):{"isPublic":true}}}));
            }
            assert_eq!(path,"/v1internal:loadCodeAssist");
            assert_eq!(body.contains(PROJECT),matches!(n,3|8|12|16));
            Json(json!({"cloudaicompanionProject":if n>18 {"changed-project"}else{PROJECT},"currentTier":{"id":"free-tier"}}))
        }
    });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let account = || Account::open(PROVIDER, &f.key);
    assert!(account()?.start().await.is_err());
    assert!(account()?
        .start_google(&f.source, Enrollment::default())
        .await
        .is_err());
    assert!(received.lock().unwrap().is_empty());
    let pending = account()?
        .google_handshake(&f.source, Enrollment::default())
        .await?;
    let url = reqwest::Url::parse(pending.verification().0)?;
    let fields: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    let destination = reqwest::Url::parse(&fields["redirect_uri"])?;
    assert_eq!(destination.host_str(), Some("127.0.0.1"));
    let mut url = destination;
    url.query_pairs_mut()
        .append_pair("code", "fixture-only")
        .append_pair("state", &fields["state"]);
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let (callback, change) = timeout(Duration::from_secs(6), async {
        tokio::join!(http.get(url).send(), pending.poll_checked(|| true))
    })
    .await?;
    assert_eq!(callback?.status(), 200);
    let row = change?.finish(PROVIDER)?;
    assert!(f.source.verifies(&f.key, &row));
    for marker in [SECRET, PROJECT, ACCESS, REFRESH, "example.test"] {
        assert!(!row.to_string().contains(marker));
    }
    let login = principal(PROVIDER, &row).unwrap();
    assert!(account()?.refresh(row.clone()).await.is_err());
    assert!(account()?
        .refresh_google(&f.source, row.clone(), || true)
        .await
        .is_err());
    assert!(account()?
        .google_renew(&f.source, row.clone(), || false)
        .await
        .is_err());
    let next = account()?
        .google_renew(&f.source, row, || true)
        .await?
        .finish(PROVIDER)?;
    assert!(f.source.verifies(&f.key, &next));
    assert_eq!(principal(PROVIDER, &next).unwrap(), login);
    assert!(inspect_token(
        &account()?.store,
        PROVIDER,
        &next,
        now()?,
        |t| t == "replacement-token"
    )?);
    for _ in ["changed account", "missing account", "changed project"] {
        assert!(account()?
            .google_renew(&f.source, next.clone(), || true)
            .await
            .is_err());
    }
    task.abort();
    assert_eq!(
        *received.lock().unwrap(),
        [
            "/token",
            "/v1internal:loadCodeAssist",
            "/v1internal:loadCodeAssist",
            "/oauth2/v1/userinfo",
            "/v1internal:fetchAvailableModels",
            "/token",
            "/v1internal:loadCodeAssist",
            "/v1internal:loadCodeAssist",
            "/oauth2/v1/userinfo",
            "/token",
            "/v1internal:loadCodeAssist",
            "/v1internal:loadCodeAssist",
            "/oauth2/v1/userinfo",
            "/token",
            "/v1internal:loadCodeAssist",
            "/v1internal:loadCodeAssist",
            "/oauth2/v1/userinfo",
            "/token",
            "/v1internal:loadCodeAssist"
        ]
    );
    Ok(())
}
