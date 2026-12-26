#[cfg(test)]
mod callback;
#[cfg(test)]
pub(super) mod pkce;

use super::sealed;
#[cfg(test)]
use super::{now, Account, Change, INVALID};
#[cfg(test)]
use anyhow::{anyhow, ensure, Context, Result};
#[cfg(test)]
use axum::body::Bytes;
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE},
    Engine,
};
#[cfg(test)]
use reqwest::{header, Client, StatusCode};
#[cfg(test)]
use serde::{de::IgnoredAny, Deserialize, Deserializer};
use serde_json::Value;
#[cfg(test)]
use std::time::Duration;
use zeroize::Zeroizing;

const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
#[cfg(test)]
const ENDPOINT: &str = "https://auth.x.ai/oauth2/token";
#[cfg(test)]
const LIMIT: usize = 64 * 1024;
const MAX_EXPIRY: u64 = 253_402_300_799;

#[derive(PartialEq)]
pub(super) enum Choice {
    Key,
    Subscription,
}

pub(super) fn choice(cloud: &Value) -> Option<Choice> {
    let policy = match &cloud["xai_credential_policy"] {
        Value::Null => "",
        Value::String(value) => value.as_str(),
        _ => return None,
    };
    if policy == super::XAI_PER_CHAT {
        return (cloud["oauth"].is_null()
            || cloud["oauth"].is_object() && cloud["oauth"].get("xai").is_none())
        .then_some(Choice::Key);
    }
    if policy == "api_key_only" {
        return Some(Choice::Key);
    }
    if !matches!(
        policy,
        "" | "subscription_first" | "subscription_only" | "try_both"
    ) || !(cloud["oauth"].is_null() || cloud["oauth"].is_object())
    {
        return None;
    }
    let Some(row) = cloud["oauth"].get("xai") else {
        return policy.is_empty().then_some(Choice::Key);
    };
    if !super::owned("xai", row) {
        return None;
    }
    Some(Choice::Subscription)
}

fn valid_scope(scope: &str) -> bool {
    scope.len() <= 1024 && scope.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
}

fn valid_account(id: &str) -> bool {
    id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:@".contains(&b))
}

fn envelope(value: &Value) -> bool {
    if !sealed(value) {
        return false;
    }
    let Some((_, body)) = value.as_str().and_then(|s| s.split_once(':')) else {
        return false;
    };
    let codec = if cfg!(windows) { STANDARD } else { URL_SAFE };
    codec.decode(body).is_ok_and(|bytes| {
        let bytes = Zeroizing::new(bytes);
        if cfg!(windows) {
            bytes.len() >= 16
        } else {
            bytes.len() >= 73 && bytes[0] == 0x80 && (bytes.len() - 73).is_multiple_of(16)
        }
    })
}

pub(super) fn owned(row: &Value) -> bool {
    let Some(expiry) = row["expires_at"].as_u64() else {
        return false;
    };
    row.as_object().is_some_and(|r| {
        r.keys().all(|k| {
            matches!(
                k.as_str(),
                "provider"
                    | "client_id"
                    | "auth_flow"
                    | "token_type"
                    | "managed_external"
                    | "scope"
                    | "account_id"
                    | "expires_at"
                    | "native_login"
                    | "access_token"
                    | "refresh_token"
            )
        })
    }) && row["client_id"] == CLIENT_ID
        && row["auth_flow"] == "pkce"
        && row
            .get("scope")
            .is_none_or(|s| s.as_str().is_some_and(valid_scope))
        && row
            .get("account_id")
            .is_none_or(|s| s.as_str().is_some_and(valid_account))
        && row
            .get("native_login")
            .is_none_or(|s| s.as_str().is_some_and(super::valid_login))
        && row
            .get("refresh_token")
            .is_none_or(|s| s == "" || envelope(s))
        && ((row["access_token"] == "" && expiry == 0)
            || (envelope(&row["access_token"]) && (1..=MAX_EXPIRY).contains(&expiry)))
}

#[cfg(test)]
fn token(value: &str) -> bool {
    (1..=16 * 1024).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

#[cfg(test)]
struct Secret(Zeroizing<String>);

#[cfg(test)]
impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self(Zeroizing::new(s)))
    }
}

#[cfg(test)]
#[derive(Deserialize)]
#[serde(untagged)]
enum Lifetime {
    Number(u64),
    Text(String),
}

#[cfg(test)]
#[derive(Deserialize)]
struct Reply {
    access_token: Secret,
    refresh_token: Option<Secret>,
    token_type: Option<Secret>,
    scope: Option<Secret>,
    account_id: Option<Secret>,
    expires_in: Option<Lifetime>,
    error: Option<IgnoredAny>,
    error_description: Option<IgnoredAny>,
}

#[cfg(test)]
impl Reply {
    fn finish(self, account: Account, mut row: Value, previous: &str) -> Result<Change> {
        ensure!(
            account.provider == "xai"
                && self.error.is_none()
                && self.error_description.is_none()
                && self.token_type.is_none_or(|s| s.0.as_str() == "Bearer")
                && token(&self.access_token.0),
            INVALID
        );
        let lifetime = match self.expires_in {
            None => 3600,
            Some(Lifetime::Number(n)) => n,
            Some(Lifetime::Text(s)) => s.parse::<u64>().ok().context(INVALID)?,
        };
        let expiry = now()?.checked_add(lifetime).context(INVALID)?;
        ensure!(lifetime > 0 && expiry <= MAX_EXPIRY, INVALID);
        let refresh = self
            .refresh_token
            .as_ref()
            .map(|s| s.0.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(previous);
        let login = previous.is_empty();
        ensure!(token(refresh) || login && refresh.is_empty(), INVALID);
        let clean = |value: &str| {
            [previous, refresh, self.access_token.0.as_str()]
                .iter()
                .all(|v| v.is_empty() || !value.contains(v))
        };
        if let Some(id) = self.account_id.filter(|s| !s.0.is_empty()) {
            ensure!(
                valid_account(&id.0)
                    && clean(&id.0)
                    && (login || row["account_id"] == id.0.as_str()),
                INVALID
            );
            if login {
                row["account_id"] = id.0.as_str().into();
            }
        }
        if let Some(scope) = self.scope.filter(|s| !s.0.is_empty()) {
            ensure!(valid_scope(&scope.0) && clean(&scope.0), INVALID);
            row["scope"] = scope.0.as_str().into();
        }
        account.seal_tokens(&self.access_token.0, refresh, expiry, row)
    }
}

#[cfg(test)]
fn complete(reply: Reply, account: Account) -> Result<Change> {
    let row = serde_json::json!({
        "provider":"xai","client_id": CLIENT_ID,"auth_flow":"pkce",
        "token_type":"Bearer","managed_external":false,"account_id":"",
        "scope":"","expires_at":0,"access_token":"","refresh_token":""
    });
    reply.finish(account, row, "")
}

#[cfg(test)]
pub(super) async fn authorize(
    pending: pkce::Pending,
    account: Account,
    current: impl Fn() -> bool + Send,
) -> Result<Change> {
    let proof = &account;
    let reply = pending
        .poll(move || current() && proof.verify().is_ok())
        .await?;
    complete(reply, account)
}

#[cfg(test)]
fn form(previous: &str) -> Bytes {
    let prefix = "grant_type=refresh_token&client_id=";
    let mut body = Zeroizing::new(Vec::with_capacity(128 + 3 * previous.len()));
    body.extend_from_slice(prefix.as_bytes());
    body.extend_from_slice(CLIENT_ID.as_bytes());
    body.extend_from_slice(b"&refresh_token=");
    const HEX: &[u8] = b"0123456789ABCDEF";
    for b in previous.bytes() {
        if b.is_ascii_alphanumeric() || b"-_*.".contains(&b) {
            body.push(b);
        } else {
            body.extend_from_slice(&[b'%', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]]);
        }
    }
    Bytes::from_owner(body)
}

#[cfg(test)]
struct Issuer {
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

#[cfg(test)]
impl Issuer {
    async fn request(&self, previous: &str) -> Result<Reply> {
        ensure!(token(previous), INVALID);
        let endpoint = ENDPOINT;
        #[cfg(test)]
        let local;
        #[cfg(test)]
        let endpoint = if let Some(addr) = self.local {
            ensure!(addr.ip().is_loopback() && addr.port() != 0, INVALID);
            local = format!("http://{addr}/oauth2/token");
            &local
        } else {
            endpoint
        };
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!(INVALID))?;
        let mut response = client
            .post(endpoint)
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form(previous))
            .send()
            .await
            .map_err(|_| anyhow!(INVALID))?;
        ensure!(
            response.status() == StatusCode::OK
                && response.content_length().is_none_or(|n| n <= LIMIT as u64),
            INVALID
        );
        let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
        while let Some(bytes) = response.chunk().await.map_err(|_| anyhow!(INVALID))? {
            ensure!(bytes.len() <= LIMIT - data.len(), INVALID);
            data.extend_from_slice(&bytes);
        }
        serde_json::from_slice(&data).map_err(|_| anyhow!(INVALID))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        active, available, editable, manages, owned, permits_key, permitted, principal, status,
        supported,
    };
    use super::*;
    use axum::{
        extract::Form,
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::post,
        Json, Router,
    };
    use serde_json::json;
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };
    use tokio::{net::TcpListener, task::JoinHandle};

    const PROVIDER: &str = "xai";
    const OLD: &str = "fixture-old+/=&%";
    const MARKER: &str = "fixture-sensitive-marker";
    const BASE: &str = "https://api.x.ai/v1";

    fn imported() -> Value {
        let fixture = |marker| {
            let mut frame = [marker; 73];
            frame[0] = 0x80;
            if cfg!(windows) {
                format!("dpapi:{}", STANDARD.encode(frame))
            } else {
                format!("fernet:{}", URL_SAFE.encode(frame))
            }
        };
        json!({
            "client_id":CLIENT_ID, "auth_flow":"pkce", "token_type":"Bearer",
            "scope":"openid profile email offline_access grok-cli:access api:access",
            "managed_external":false,"expires_at":now().unwrap() + 10_000,
            "access_token":fixture(1),
            "refresh_token":fixture(2)
        })
    }

    fn mixed(row: Value) -> Value {
        json!({
            "keys":{"xai":"key-placeholder"},
            "credential_pools":{"xai":[{"secret":"pool-placeholder"}]},
            "provider_options":{"xai":{"enabled":true,"base_url":BASE,"models":["grok-4.6"]}},
            "oauth":{"xai":row}
        })
    }

    fn selection(cloud: &Value) -> (bool, bool) {
        (available(cloud, PROVIDER), permits_key(cloud, PROVIDER))
    }

    #[test]
    fn chooses_one_billing_path_before_any_request() {
        assert!(manages(PROVIDER) && !supported(PROVIDER));
        assert!(!manages("grok"));
        let mut cloud = mixed(imported());
        for policy in [
            Value::Null,
            json!(""),
            json!("subscription_first"),
            json!("subscription_only"),
            json!("try_both"),
        ] {
            cloud["xai_credential_policy"] = policy;
            assert_eq!(selection(&cloud), (true, false));
            assert!(permitted(&cloud, PROVIDER) && editable(&cloud, PROVIDER));
            let mut expired = cloud.clone();
            expired["oauth"]["xai"]["expires_at"] = 1.into();
            assert_eq!(selection(&expired), (true, false));
            expired["oauth"]["xai"]["refresh_token"] = "".into();
            assert_eq!(selection(&expired), (true, false));
            for absent in [json!({}), Value::Null] {
                let mut fresh = cloud.clone();
                fresh["oauth"]["xai"] = absent;
                assert_eq!(selection(&fresh), (false, false));
                assert!(super::super::xai_key_setup(&fresh, PROVIDER));
            }
            let mut missing = cloud.clone();
            missing["oauth"] = json!({});
            let blank = missing["xai_credential_policy"].is_null()
                || missing["xai_credential_policy"] == "";
            assert_eq!(selection(&missing), (false, blank));
            assert_eq!(super::super::xai_key_setup(&missing, PROVIDER), !blank);
            let mut malformed = cloud.clone();
            malformed["oauth"]["xai"] = json!({"account":"unknown"});
            assert_eq!(selection(&malformed), (false, false));
        }
        cloud["xai_credential_policy"] = "api_key_only".into();
        assert_eq!(selection(&cloud), (false, true));
        assert!(!permitted(&cloud, PROVIDER));
        cloud["oauth"]["xai"] = json!({"account":"unknown"});
        assert_eq!(selection(&cloud), (false, true));
        for bad in [json!("wrong"), json!(false), json!([]), json!(0)] {
            cloud["xai_credential_policy"] = bad;
            assert_eq!(selection(&cloud), (false, false));
        }
        for id in ["minimax-oauth", "minimax-oauth-cn", "openai-codex"] {
            assert!(supported(id) && manages(id) && available(&cloud, id));
            assert!(!permits_key(&cloud, id));
            cloud["keys"][id] = "other".into();
            assert!(!permitted(&cloud, id));
        }
        assert!(permits_key(&cloud, "openai"));
        cloud["oauth"]["openai"] = json!({"foreign":true});
        assert!(!permits_key(&cloud, "openai"));
    }

    #[test]
    fn only_app_managed_pkce_rows_and_fixed_destinations_are_accepted() {
        let row = imported();
        let at = row["expires_at"].as_u64().unwrap();
        assert!(owned(PROVIDER, &row));
        assert!(active(PROVIDER, &row, at));
        assert!(Account::due(PROVIDER, &row, at - 120));
        assert!(!Account::due(PROVIDER, &row, at - 121));
        assert!(!owned("openai-codex", &row));
        for (field, value) in [
            ("client_id", json!("external")),
            ("provider", json!("other")),
            ("auth_flow", json!("device_code")),
            ("managed_external", json!(true)),
            ("managed_external", json!("false")),
            ("token_type", json!("Basic")),
            ("access_token", json!("plain:unprotected")),
            (
                "access_token",
                json!(if cfg!(windows) {
                    "dpapi:broken"
                } else {
                    "fernet:broken"
                }),
            ),
            ("refresh_token", json!("wrong-platform:sample")),
            ("native_login", json!("other")),
            ("expires_at", json!(-1)),
            ("expires_at", json!(0)),
            ("expires_at", json!(MAX_EXPIRY + 1)),
            ("expires_at", json!("300")),
            ("account_id", json!("owner\r\nother")),
            ("scope", json!("scope\u{0}suffix")),
            ("scope", json!("a".repeat(1025))),
            ("token_url", json!("https://other.invalid")),
            ("client_secret", json!("unknown")),
        ] {
            let mut invalid = row.clone();
            invalid[field] = value;
            assert!(!owned(PROVIDER, &invalid), "{field}");
            assert!(!Account::due(PROVIDER, &invalid, at));
            assert!(principal(PROVIDER, &invalid).is_none());
            assert_eq!(selection(&mixed(invalid)), (false, false));
        }
        for options in [
            json!({"base_url":"https://api.x.ai.invalid/v1"}),
            json!({"base_url":"https://api.x.ai/v1?test"}),
            json!({"base_url":"http://127.0.0.1:8000/v1"}),
            json!({"client_id":CLIENT_ID}),
            json!({"auth_flow":"pkce"}),
            json!({"enabled":false}),
            json!({"profile":{"base":"other"}}),
            json!({"synthetic_auth":true}),
            json!({"models":false}),
        ] {
            let mut cloud = mixed(row.clone());
            cloud["provider_options"]["xai"] = options;
            assert!(!permitted(&cloud, PROVIDER));
            assert!(!permits_key(&cloud, PROVIDER));
        }
        let mut invalidated = row;
        invalidated["access_token"] = "".into();
        invalidated["expires_at"] = 0.into();
        invalidated["account_id"] = "".into();
        assert!(active(PROVIDER, &invalidated, at));
        assert!(Account::due(PROVIDER, &invalidated, at));
        let state = status(PROVIDER, &invalidated, at);
        assert!(state["disconnect_only"] == true && state["stored"] == true);
        assert!(
            state["needs_refresh"] == false
                && state["usable"] == false
                && state["connected"] == false
        );
        assert_eq!(state["adapter"], "xai.responses");
        assert_eq!(state["auth_flow"], "pkce");
    }

    type Fields = BTreeMap<String, String>;

    struct Fixture {
        issuer: Issuer,
        seen: Arc<Mutex<Vec<Fields>>>,
        task: JoinHandle<()>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn fixture(
        answer: impl Fn(usize) -> Response + Send + Sync + Clone + 'static,
    ) -> Fixture {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let router = Router::new().route(
            "/oauth2/token",
            post(
                move |headers: HeaderMap, Form(fields): Form<Fields>| async move {
                    assert_eq!(
                        headers[header::CONTENT_TYPE],
                        "application/x-www-form-urlencoded"
                    );
                    assert_eq!(headers[header::ACCEPT], "application/json");
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    let mut rows = requests.lock().unwrap();
                    let response = answer(rows.len());
                    rows.push(fields);
                    response
                },
            ),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Fixture {
            issuer: Issuer {
                local: Some(address),
            },
            seen,
            task,
        }
    }

    fn rejected<T>(result: Result<T>) {
        let error = result.err().expect("invalid refresh was accepted");
        let message = format!("{error:?} {error:#}");
        for private in [OLD, MARKER, "http", "fernet:", "dpapi:"] {
            assert!(!message.contains(private));
        }
    }

    #[tokio::test]
    async fn limits_error_bodies_does_not_redirect_or_retry_and_keeps_errors_opaque() {
        let server = fixture(|idx| match idx {
            0 => (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "/oauth2/token")],
                MARKER,
            )
                .into_response(),
            1 => (StatusCode::TOO_MANY_REQUESTS, MARKER).into_response(),
            2 => (StatusCode::BAD_GATEWAY, MARKER).into_response(),
            3 => Json(json!({"access_token":MARKER,"padding":"a".repeat(LIMIT)})).into_response(),
            4 => r#"{"access_token":"duplicate","access_token":"other"}"#.into_response(),
            5 => Json(json!({"error_description":MARKER})).into_response(),
            _ => panic!("unexpected retry"),
        })
        .await;
        for invalid in ["", "line\nbreak", "two words", &"a".repeat(16 * 1024 + 1)] {
            rejected(server.issuer.request(invalid).await);
        }
        for count in 1..=6 {
            rejected(server.issuer.request(OLD).await);
            assert_eq!(server.seen.lock().unwrap().len(), count);
        }
    }

    #[cfg(unix)]
    pub(super) fn vault() -> (tempfile::TempDir, std::path::PathBuf) {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = dir.path().join("synthetic.key");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&key)
            .unwrap();
        writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
        (dir, key)
    }

    #[cfg(unix)]
    fn expired(account: &Account) -> Value {
        let mut row = imported();
        row["expires_at"] = 1.into();
        row["access_token"] = account
            .store
            .seal("fixture-access")
            .unwrap()
            .encoded()
            .into();
        row["refresh_token"] = account.store.seal(OLD).unwrap().encoded().into();
        row["account_id"] = "fixture-owner".into();
        row
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn python_record_only_refresh_uses_one_form_and_preserves_the_account() {
        use super::super::{account_id, inspect_token};
        let (_dir, key) = vault();
        let account = || Account::open(PROVIDER, &key).unwrap();
        rejected(account().start().await);
        let mut row = expired(&account());
        let login = principal(PROVIDER, &row).unwrap();
        let now = now().unwrap();
        assert!(inspect_token(&account().store, PROVIDER, &row, now, |_| ()).is_err());
        row["access_token"] = "".into();
        row["expires_at"] = 0.into();
        let original = row.clone();
        let server = fixture(|idx| Json(match idx {
            0 => json!({"access_token":MARKER,"expires_in":"7200"}),
            1 => json!({"access_token":"fixture-next","refresh_token":"fixture-rotated","account_id":"fixture-owner","expires_in":120,"scope":"grok"}),
            2 => json!({"access_token":"fixture-last","refresh_token":"","scope":""}),
            _ => panic!("unexpected retry"),
        }).into_response()).await;
        for (i, expected) in [MARKER, "fixture-next", "fixture-last"]
            .into_iter()
            .enumerate()
        {
            let previous = if i == 2 { "fixture-rotated" } else { OLD };
            let reply = server.issuer.request(previous).await.unwrap();
            let old_token = row["refresh_token"].clone();
            let change = reply.finish(account(), row, previous).unwrap();
            row = change.finish(PROVIDER).unwrap();
            assert_eq!(login, principal(PROVIDER, &row).unwrap());
            assert_eq!(row["account_id"], "fixture-owner");
            assert!(account_id(PROVIDER, &row).unwrap().is_none());
            assert_eq!(row["refresh_token"] == old_token, i != 1);
            assert_eq!(
                row["scope"],
                if i == 0 {
                    original["scope"].as_str().unwrap()
                } else {
                    "grok"
                }
            );
            assert!(
                inspect_token(&account().store, PROVIDER, &row, now, |secret| secret
                    == expected)
                .unwrap()
            );
            assert!(active(PROVIDER, &row, now));
            assert!(!row.to_string().contains(expected));
            assert!(!row.to_string().contains("fixture-rotated"));
            let state = status(PROVIDER, &row, now);
            assert_eq!(state["connected"], false);
            assert_eq!(state["disconnect_only"], true);
            assert_eq!(state["account_id_present"], true);
            for key in [
                expected,
                previous,
                "fixture-owner",
                "grok",
                "fernet:",
                &login,
                CLIENT_ID,
            ] {
                assert!(!state.to_string().contains(key));
            }
            let requests = server.seen.lock().unwrap();
            assert_eq!(requests.len(), i + 1);
            assert_eq!(requests[i].len(), 3);
            assert_eq!(requests[i]["grant_type"], "refresh_token");
            assert_eq!(requests[i]["client_id"], CLIENT_ID);
            assert_eq!(requests[i]["refresh_token"], previous);
        }
        let mut other = row.clone();
        other["account_id"] = "other".into();
        assert_ne!(principal(PROVIDER, &other), Some(login));
        std::fs::write(&key, fernet::Fernet::generate_key()).unwrap();
        assert!(inspect_token(&account().store, PROVIDER, &row, now, |_| ()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_invalid_token_responses_and_changed_vault_without_exposing_data() {
        let (_dir, key) = vault();
        let account = || Account::open(PROVIDER, &key).unwrap();
        let row = expired(&account());
        for (field, value) in [
            ("token_type", json!("Basic")),
            ("error", json!(MARKER)),
            ("error_description", json!(MARKER)),
            ("expires_in", json!(0)),
            ("expires_in", json!("invalid")),
            ("expires_in", json!(u64::MAX)),
            ("account_id", json!("fixture-other")),
            ("scope", json!("invalid\nscope")),
            ("scope", json!(MARKER)),
            ("refresh_token", json!("bad token")),
            ("access_token", json!("")),
            ("access_token", json!("x".repeat(16 * 1024 + 1))),
        ] {
            let mut body = json!({"access_token":MARKER,"expires_in":7200});
            body[field] = value;
            let reply = serde_json::from_value::<Reply>(body).unwrap();
            rejected(reply.finish(account(), row.clone(), OLD));
        }
        let pending = account();
        let reply =
            serde_json::from_value::<Reply>(json!({"access_token":MARKER,"expires_in":7200}))
                .unwrap();
        let change = reply.finish(pending, row, OLD).unwrap();
        std::fs::write(&key, fernet::Fernet::generate_key()).unwrap();
        rejected(change.finish(PROVIDER));
    }

    #[cfg(unix)]
    #[test]
    fn default_and_explicit_lifetimes_do_not_post_on_every_turn() {
        let (_dir, key) = vault();
        for lifetime in [None, Some(3600), Some(7200)] {
            let account = Account::open(PROVIDER, &key).unwrap();
            let mut body = json!({"access_token":MARKER,"refresh_token":OLD});
            if let Some(seconds) = lifetime {
                body["expires_in"] = json!(seconds);
            }
            let start = now().unwrap();
            let row = complete(serde_json::from_value(body).unwrap(), account)
                .unwrap()
                .finish(PROVIDER)
                .unwrap();
            let expires = row["expires_at"].as_u64().unwrap();
            let issued = expires - lifetime.unwrap_or(3600);
            assert!((start..=now().unwrap()).contains(&issued));
            for clock in [issued, issued + 1, expires - 121] {
                assert!(!Account::due(PROVIDER, &row, clock));
            }
            assert!(Account::due(PROVIDER, &row, expires - 120));
            assert!(Account::due(PROVIDER, &row, expires));
        }
    }

    #[cfg(unix)]
    #[test]
    fn fresh_grants_seal_only_valid_metadata_and_do_not_inherit_an_old_identity() {
        let (_dir, key) = vault();
        let login = |body: &Value| {
            let account = Account::open(PROVIDER, &key).unwrap();
            let reply = serde_json::from_value(body.clone()).unwrap();
            complete(reply, account).and_then(|change| change.finish(PROVIDER))
        };
        let plain = json!({"access_token":MARKER,"expires_in":60,"account_id":"synthetic-user","scope":"openid"});
        let first = login(&plain).unwrap();
        assert_eq!(first["account_id"], "synthetic-user");
        assert_eq!(first["refresh_token"], "");
        assert!(active(PROVIDER, &first, now().unwrap()));
        assert!(!Account::due(PROVIDER, &first, now().unwrap()));
        assert!(!first.to_string().contains(MARKER));
        let mut grant = plain.clone();
        grant["refresh_token"] = "fixture-rotation-only".into();
        let other = login(&grant).unwrap();
        assert!(sealed(&other["refresh_token"]));
        assert!(Account::due(PROVIDER, &other, now().unwrap()));
        assert_ne!(principal(PROVIDER, &first), principal(PROVIDER, &other));
        assert_ne!(
            principal(PROVIDER, &other),
            principal(PROVIDER, &login(&grant).unwrap())
        );
        for (field, value) in [
            ("expires_in", json!(0)),
            ("expires_in", json!(-1)),
            ("expires_in", json!(MAX_EXPIRY)),
            ("token_type", json!("Other")),
            ("scope", json!("fixture-rotation-only")),
            ("account_id", json!(MARKER)),
            ("account_id", json!("bad\nuser")),
            ("access_token", json!("")),
            ("refresh_token", json!("\n")),
            ("error", json!("declined")),
        ] {
            let mut bad = grant.clone();
            bad[field] = value;
            let outcome = serde_json::from_value(bad)
                .ok()
                .and_then(|reply| complete(reply, Account::open(PROVIDER, &key).unwrap()).ok());
            assert!(outcome.is_none(), "{field}");
        }
    }
}
