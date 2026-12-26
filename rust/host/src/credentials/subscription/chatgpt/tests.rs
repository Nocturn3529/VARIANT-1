use super::*;
use crate::credentials::subscription::{active, editable, principal, status, with_access};
use axum::{
    extract::{Form, OriginalUri},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

const CLIENT: &str = "oaiapp_synthetic";
const ACCESS: &str = "offline-auth-test";
const REFRESH: &str = "offline-refresh+/=&%";
const NONCE: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const IDENTITY: &str = include_str!("identity_fixture.json");
type Fields = BTreeMap<String, String>;

// Synthetic RS256 vector, valid only under this test's ephemeral public key.
// No private key, credential, identity, or provider response was imported.
fn identity() -> (String, Value) {
    let values: Value = serde_json::from_str(IDENTITY).unwrap();
    let token = ["header", "claims", "signature"]
        .map(|n| values[n].as_str().unwrap())
        .join(".");
    (
        token,
        json!({"keys":[{"kty":"RSA","kid":"local","alg":"RS256","use":"sig","n":values["n"],"e":"AQAB"}]}),
    )
}

fn private_selector(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("synthetic-only.key");
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    }
    #[cfg(windows)]
    std::fs::write(&path, b"test-selector").unwrap();
    path.canonicalize().unwrap()
}

#[test]
fn verifies_only_matching_signed_tokens_with_the_correct_nonce_and_issuer_key() {
    let (token, jwks) = identity();
    let keys: identity::Keys = serde_json::from_value(jwks.clone()).unwrap();
    let at = now().unwrap();
    let subject = keys.verify(&token, CLIENT, Some(NONCE), at).unwrap();
    assert_eq!(subject.len(), 64);
    assert!(keys.verify(&token, "another", Some(NONCE), at).is_err());
    assert!(keys.verify(&token, CLIENT, Some("wrong"), at).is_err());
    assert!(keys
        .verify(&token, CLIENT, Some(NONCE), 4_102_444_800)
        .is_err());
    let mut bad = token.clone();
    let i = token.rfind('.').unwrap() + 1;
    bad.replace_range(
        i..i + 1,
        if token.as_bytes()[i] == b'A' {
            "B"
        } else {
            "A"
        },
    );
    assert!(keys.verify(&bad, CLIENT, Some(NONCE), at).is_err());
    for (key, value) in [
        ("kid", "wrong"),
        ("use", "enc"),
        ("kty", "oct"),
        ("alg", "none"),
    ] {
        let mut wrong = jwks.clone();
        wrong["keys"][0][key] = value.into();
        let invalid: identity::Keys = serde_json::from_value(wrong).unwrap();
        assert!(invalid.verify(&token, CLIENT, Some(NONCE), at).is_err());
    }
    let duplicate: identity::Keys =
        serde_json::from_value(json!({"keys":[jwks["keys"][0],jwks["keys"][0]]})).unwrap();
    assert!(duplicate.verify(&token, CLIENT, Some(NONCE), at).is_err());
}

#[test]
fn a_sealed_access_token_alone_cannot_create_a_plan_grant_or_switch_accounts() {
    let root = tempfile::tempdir().unwrap();
    let path = private_selector(root.path());
    let store = CredentialStore::open(&path).unwrap();
    let row = fixture(
        &path,
        ACCESS,
        json!([{"id":"gpt-example","label":"GPT Example"}]),
    );
    let at = now().unwrap();
    assert!(active(CHATGPT, &row, at));
    assert!(with_access(&store, CHATGPT, &row, at, |token| token == ACCESS).unwrap());
    for (key, value) in [
        (
            "access_token",
            json!(store.seal("pay-as-you-go").unwrap().encoded()),
        ),
        (
            "refresh_token",
            json!(store.seal("other-session").unwrap().encoded()),
        ),
        ("auth_flow", json!("device_code")),
        ("scope", json!("openid chatgpt.tokens.use.direct.other")),
        ("scope", json!("another chatgpt.tokens.use.direct")),
        ("registration_id", json!("a".repeat(16))),
        ("native_login", json!("a".repeat(64))),
        ("expires_at", json!(at + 7200)),
    ] {
        let mut changed = row.clone();
        changed[key] = value;
        assert!(
            with_access(&store, CHATGPT, &changed, at, |_| panic!("grant escaped")).is_err(),
            "{key}"
        );
    }
    let mut altered = row.clone();
    altered["registrations"][0]["subject"] = "b".repeat(64).into();
    assert!(!active(CHATGPT, &altered, at));
    assert!(!editable(
        &json!({"oauth":{CHATGPT:row},"keys":{CHATGPT:"another"}}),
        CHATGPT
    ));
}

#[tokio::test]
async fn reauthorization_is_bound_to_an_issued_client_and_host_even_after_sign_out() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = private_selector(dir.path());
    let account = || Account::open(CHATGPT, &path);
    let row = fixture(
        &path,
        ACCESS,
        json!([{"id":"gpt-example","label":"GPT Example"}]),
    );
    let active = status(CHATGPT, &row, now()?);
    assert_eq!(active["registrations"][0]["active"], true);
    assert_eq!(active["scope"], DIRECT);
    let id = active["registrations"][0]["id"].as_str().unwrap();
    let signed_out = json!({"provider":CHATGPT,"registrations":row["registrations"]});
    let public = status(CHATGPT, &signed_out, now()?);
    assert_eq!(public["stored"], false);
    assert_eq!(public["registrations"][0]["active"], false);
    assert!(!public.to_string().contains(CLIENT));
    let first = account()?
        .start_chatgpt(dir.path(), &Value::Null, "")
        .await?;
    let second = account()?
        .start_chatgpt(dir.path(), &signed_out, id)
        .await?;
    let query = |pending: &Authorization| {
        reqwest::Url::parse(pending.verification().0)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect::<Fields>()
    };
    let initial = query(&first);
    let next = query(&second);
    assert_eq!(initial["client_id"], DYNAMIC);
    assert_eq!(initial["agent_name_hint"], "VARIANT-1");
    assert_eq!(next["client_id"], CLIENT);
    assert!(!next.contains_key("agent_name_hint"));
    assert!(!next.contains_key("id_token_hint"));
    assert_eq!(initial["ext_agent_host_id"], next["ext_agent_host_id"]);
    assert!(next["ext_agent_host_id"].starts_with("urn:uuid:"));
    for field in ["state", "nonce", "code_challenge"] {
        assert_eq!(initial[field].len(), 43);
        assert_ne!(initial[field], next[field]);
    }
    assert_eq!(
        initial["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(first.verifier.as_bytes()))
    );
    assert!(account()?
        .start_chatgpt(dir.path(), &signed_out, "wrong")
        .await
        .is_err());
    assert!(account()?
        .start_chatgpt(dir.path(), &row, "")
        .await
        .is_err());
    let mut fake = signed_out.clone();
    fake["registrations"][0]["proof"] = row["access_token"].clone();
    assert!(account()?
        .start_chatgpt(dir.path(), &fake, id)
        .await
        .is_err());
    let mut registrations = registration::records(&signed_out).unwrap().to_vec();
    let store = CredentialStore::open(&path)?;
    assert!(
        registration::register(&store, &mut registrations, id, CLIENT, &"b".repeat(64)).is_err()
    );
    assert!(registration::register(
        &store,
        &mut registrations,
        id,
        "oaiapp_other",
        &"a".repeat(64)
    )
    .is_err());
    let id2 = registration::register(
        &store,
        &mut registrations,
        "",
        "oaiapp_other",
        &"a".repeat(64),
    )?;
    assert_ne!(id2, id);
    assert_eq!(
        registration::select(&store, &registrations, id)?,
        Some(CLIENT)
    );
    Ok(())
}

#[derive(Default)]
struct Seen {
    forms: Vec<Fields>,
    keys: usize,
    models: usize,
}

struct Server {
    address: std::net::SocketAddr,
    seen: Arc<Mutex<Seen>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Server {
    fn issuer(&self) -> Issuer {
        Issuer::fixture(self.address)
    }

    async fn open(scope: &'static str, reflect: bool) -> Self {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let records = seen.clone();
        let exchange = move |OriginalUri(uri): OriginalUri,
                             headers: HeaderMap,
                             Form(form): Form<Fields>| async move {
            assert!(uri.query().is_none() && !headers.contains_key("authorization"));
            let refresh = form.contains_key("refresh_token");
            assert_eq!(form["client_id"], CLIENT);
            records.lock().unwrap().forms.push(form);
            if uri.path().ends_with("/revoke") {
                StatusCode::OK.into_response()
            } else if refresh {
                Json(
                    json!({"access_token":"updated-access","refresh_token":"rotated",
                    "token_type":"Bearer","expires_in":1800}),
                )
                .into_response()
            } else {
                Json(
                    json!({"access_token":ACCESS,"refresh_token":REFRESH,"id_token":identity().0,
                    "scope":scope,"token_type":"Bearer","expires_in":3600}),
                )
                .into_response()
            }
        };
        let keys = seen.clone();
        let models = seen.clone();
        let app=Router::new()
            .route("/api/accounts/oauth/token",post(exchange.clone()))
            .route("/api/accounts/oauth/revoke",post(exchange))
            .route("/.well-known/jwks.json",get(move |headers:HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                keys.lock().unwrap().keys+=1;
                Json(identity().1)
            }))
            .route("/v1/models",get(move |headers:HeaderMap| async move {
                assert_eq!(headers["authorization"], format!("Bearer {ACCESS}"));
                assert_eq!(headers["user-agent"],concat!("VARIANT-1/",env!("CARGO_PKG_VERSION")));
                assert!(!headers.contains_key("chatgpt-account-id"));
                models.lock().unwrap().models+=1;
                let name=if reflect {ACCESS} else {"GPT Example"};
                Json(json!({"models":[{"slug":"gpt-example","display_name":name,"visibility":"list"}]}))
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            address,
            seen,
            handle,
        }
    }
}

async fn authorize(mut pending: Authorization, issuer: Issuer, live: bool) -> Result<Change> {
    let redirect = pending.listener.redirect();
    let state = pending.state.to_string();
    pending.nonce = Zeroizing::new(NONCE.to_owned());
    let url=format!("{redirect}?code=example%2Bcode&state={state}&client_id={CLIENT}&iss=https%3A%2F%2Fauth.openai.com");
    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let (result, returned) =
        tokio::join!(pending.finish(issuer, || live), browser.get(&url).send());
    let response = returned?;
    assert_eq!(response.status(), StatusCode::OK);
    let text = response.text().await?;
    assert!(!text.contains(&state) && !text.contains("example"));
    result
}

#[tokio::test]
async fn dynamic_registration_exchange_listing_refresh_and_revocation_use_distinct_authority(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = private_selector(dir.path());
    let server = Server::open(SCOPES, false).await;
    let account = || Account::open(CHATGPT, &path);
    let pending = account()?
        .start_chatgpt(dir.path(), &Value::Null, "")
        .await?;
    let redirect = pending.listener.redirect();
    let verifier = pending.verifier.to_string();
    let row = authorize(pending, server.issuer(), true)
        .await?
        .finish(CHATGPT)?;
    assert_eq!(row["workspace_models"][0]["id"], "gpt-example");
    let view = status(CHATGPT, &row, now()?);
    assert_eq!(view["connected"], true);
    assert_eq!(view["transport"], "responses");
    for marker in [ACCESS, REFRESH, CLIENT, "test-subject", "fernet:", "dpapi:"] {
        assert!(!view.to_string().contains(marker));
    }
    let principal_before = principal(CHATGPT, &row).unwrap();
    let refreshed = renew(account()?, row, server.issuer())
        .await?
        .finish(CHATGPT)?;
    assert_eq!(principal(CHATGPT, &refreshed).unwrap(), principal_before);
    let store = CredentialStore::open(&path)?;
    assert!(with_access(&store, CHATGPT, &refreshed, now()?, |v| v
        == "updated-access")?);
    let logout = account()?.chatgpt_revocation(&refreshed, false)?.unwrap();
    server
        .issuer()
        .revoke(&logout.client, &logout.token)
        .await?;
    let seen = server.seen.lock().unwrap();
    assert_eq!((seen.forms.len(), seen.keys, seen.models), (3, 1, 1));
    let first = &seen.forms[0];
    assert_eq!(first.len(), 6);
    assert_eq!(first["code"], "example+code");
    assert_eq!(first["code_verifier"], verifier);
    assert_eq!(first["redirect_uri"], redirect);
    assert_eq!(first["grant_type"], "authorization_code");
    assert_eq!(first["resource"], issuer::RESOURCE);
    assert_eq!(seen.forms[1].len(), 4);
    assert_eq!(seen.forms[1]["grant_type"], "refresh_token");
    assert_eq!(seen.forms[1]["resource"], issuer::RESOURCE);
    assert_eq!(seen.forms[1]["refresh_token"], REFRESH);
    assert_eq!(seen.forms[2]["token"], "rotated");
    assert_eq!(seen.forms[2]["token_type_hint"], "refresh_token");
    Ok(())
}

#[tokio::test]
async fn denial_stale_owner_or_missing_entitlement_cannot_leak_tokens_or_start_inference(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = private_selector(dir.path());
    for (scope, current, reflect, expected) in [
        ("openid email", true, false, (1, 0, 0)),
        ("chatgpt.tokens.use.direct.extra", true, false, (1, 0, 0)),
        (SCOPES, false, false, (0, 0, 0)),
        (SCOPES, true, true, (1, 1, 1)),
    ] {
        let server = Server::open(scope, reflect).await;
        let pending = Account::open(CHATGPT, &path)?
            .start_chatgpt(dir.path(), &Value::Null, "")
            .await?;
        let err = authorize(pending, server.issuer(), current)
            .await
            .err()
            .unwrap();
        assert_eq!(err.is::<PlanRequired>(), expected == (1, 0, 0));
        assert!(!err.to_string().contains(ACCESS));
        let seen = server.seen.lock().unwrap();
        assert_eq!((seen.forms.len(), seen.keys, seen.models), expected);
    }
    Ok(())
}

#[test]
fn replacing_a_listing_requires_the_original_grant_and_reseals_every_model_field() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = private_selector(dir.path());
    let store = CredentialStore::open(&path)?;
    let mut row = fixture(
        &path,
        ACCESS,
        json!([{"id":"gpt-example","label":"GPT Example"}]),
    );
    let fresh = [json!({"id":"gpt-updated","label":"New model","context_length":64000})];
    for (key, value) in [
        ("id", json!("gpt-updated")),
        ("label", json!("Local edit")),
        ("context_length", json!(64000)),
    ] {
        let mut edited = row.clone();
        edited["workspace_models"][0][key] = value;
        assert!(verify(&store, &edited).is_err());
        assert!(update_chatgpt_listing(&path, &mut edited, &fresh).is_err());
    }
    for hidden in [ACCESS, "refresh-synthetic", "signed-identity-fixture"] {
        let malicious = [json!({"id":"gpt-updated","label":format!("name {hidden}")})];
        let original = row.clone();
        assert!(update_chatgpt_listing(&path, &mut row, &malicious).is_err());
        assert_eq!(row, original);
    }
    let principal = principal(CHATGPT, &row);
    update_chatgpt_listing(&path, &mut row, &[])?;
    assert_eq!(row["listing_unavailable"], true);
    let mut modified = row.clone();
    modified
        .as_object_mut()
        .unwrap()
        .remove("listing_unavailable");
    assert!(verify(&store, &modified).is_err());
    update_chatgpt_listing(&path, &mut row, &fresh)?;
    assert!(row.get("listing_unavailable").is_none());
    assert_eq!(row["workspace_models"], json!(fresh));
    assert_eq!(
        principal,
        crate::credentials::subscription::principal(CHATGPT, &row)
    );
    verify(&store, &row)
}

#[test]
fn damaged_grants_never_yield_revocation_tokens_and_only_verified_registrations_survive(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = private_selector(dir.path());
    let mut row = fixture(
        &path,
        ACCESS,
        json!([{"id":"gpt-example", "label":"GPT Example"}]),
    );
    let account = Account::open(CHATGPT, &path)?;
    let stored = row["registrations"].clone();
    assert!(account.chatgpt_revocation(&row, true).is_err());
    // A second, forged client cannot invalidate the first client's own proof.
    let mut forged = row["registrations"][0].clone();
    forged["client_id"] = "not-issued".into();
    row["registrations"].as_array_mut().unwrap().push(forged);
    assert!(recoverable(&row));
    assert!(verify(&account.store, &row).is_err());
    assert!(account.chatgpt_revocation(&row, false).is_err());
    assert!(account.chatgpt_revocation(&row, true)?.is_none());
    assert_eq!(
        account.chatgpt_signed_out(&row)?.unwrap()["registrations"],
        stored
    );
    row["registrations"][0]["proof"] = row["access_token"].clone();
    assert!(account.chatgpt_signed_out(&row)?.is_none());
    row["managed_external"] = true.into();
    assert!(!recoverable(&row));
    assert!(account.chatgpt_signed_out(&row).is_err());
    Ok(())
}
