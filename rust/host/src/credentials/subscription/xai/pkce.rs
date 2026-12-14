use super::{callback::Callback, Reply, CLIENT_ID, ENDPOINT, LIMIT};
use anyhow::{anyhow, ensure, Context, Result};
use axum::body::Bytes;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{header, Client, RequestBuilder, StatusCode, Url};
use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize, Deserializer,
};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use zeroize::Zeroizing;

const DISCOVERY: &str = "https://auth.x.ai/.well-known/openid-configuration";
const ACCOUNT_TOKEN: &str = "https://accounts.x.ai/oauth2/token";
const AUTHORIZATION: [&str; 4] = [
    "https://auth.x.ai/oauth2/auth",
    "https://auth.x.ai/oauth2/authorize",
    "https://accounts.x.ai/oauth2/auth",
    "https://accounts.x.ai/oauth2/authorize",
];
const CALLBACK: &str = "http://127.0.0.1:56121/callback";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const LIFETIME: Duration = Duration::from_secs(300);
const FAILED: &str = "Could not authorize the xAI account.";
const EXPIRED: &str = "xAI authorization expired.";

#[derive(Deserialize)]
struct Discovery {
    #[serde(default, deserialize_with = "issuer")]
    issuer: Option<String>,
    authorization_endpoint: String,
    token_endpoint: String,
    error: Option<IgnoredAny>,
    error_description: Option<IgnoredAny>,
}

fn issuer<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl Discovery {
    fn endpoints(self) -> Result<(&'static str, &'static str)> {
        ensure!(
            self.error.is_none() && self.error_description.is_none(),
            FAILED
        );
        let authorize = AUTHORIZATION
            .into_iter()
            .find(|url| *url == self.authorization_endpoint)
            .context(FAILED)?;
        let issuer = self.issuer.as_deref();
        ensure!(
            matches!(
                issuer,
                None | Some(
                    "https://auth.x.ai"
                        | "https://auth.x.ai/"
                        | "https://accounts.x.ai"
                        | "https://accounts.x.ai/"
                )
            ),
            FAILED
        );
        let token = match self.token_endpoint.as_str() {
            ENDPOINT => ENDPOINT,
            ACCOUNT_TOKEN if issuer.is_some() => ACCOUNT_TOKEN,
            _ => return Err(anyhow!(FAILED)),
        };
        Ok((authorize, token))
    }
}

fn random<const N: usize>() -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| anyhow!(FAILED))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

fn form(fields: &[(&str, &str)]) -> Bytes {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let capacity = fields.iter().map(|(k, v)| k.len() + 2 + 3 * v.len()).sum();
    let mut body = Zeroizing::new(Vec::with_capacity(capacity));
    for (key, value) in fields {
        if !body.is_empty() {
            body.push(b'&');
        }
        body.extend_from_slice(key.as_bytes());
        body.push(b'=');
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"-_*.".contains(&b) {
                body.push(b);
            } else {
                body.extend_from_slice(&[b'%', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]]);
            }
        }
    }
    Bytes::from_owner(body)
}

async fn read<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let mut response = request
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| anyhow!(FAILED))?;
    ensure!(
        response.status() == StatusCode::OK
            && response
                .content_length()
                .is_none_or(|len| len <= LIMIT as u64),
        FAILED
    );
    let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
    while let Some(bytes) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
        ensure!(bytes.len() <= LIMIT - data.len(), FAILED);
        data.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&data).map_err(|_| anyhow!(FAILED))
}

struct Provider {
    client: Client,
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

impl Provider {
    fn new() -> Result<Self> {
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        Ok(Self {
            client,
            #[cfg(test)]
            local: None,
        })
    }

    fn target(&self, pinned: &'static str) -> Result<String> {
        #[cfg(test)]
        {
            let addr = self.local.context(FAILED)?;
            ensure!(addr.ip().is_loopback() && addr.port() != 0, FAILED);
            let path = match pinned {
                DISCOVERY => "/.well-known/openid-configuration",
                ENDPOINT | ACCOUNT_TOKEN => "/oauth2/token",
                _ => return Err(anyhow!(FAILED)),
            };
            Ok(format!("http://{addr}{path}"))
        }
        #[cfg(not(test))]
        Ok(pinned.to_owned())
    }

    async fn begin(self) -> Result<Pending> {
        let discovery: Discovery = read(self.client.get(self.target(DISCOVERY)?)).await?;
        let (authorize, token) = discovery.endpoints()?;
        #[cfg(test)]
        let (callback, redirect) = if self.local.is_some() {
            let callback = Callback::bind_fixture()?;
            let redirect = format!("http://{}/callback", callback.addr());
            (callback, redirect)
        } else {
            (Callback::bind()?, CALLBACK.to_owned())
        };
        #[cfg(not(test))]
        let (callback, redirect) = (Callback::bind()?, CALLBACK.to_owned());
        let verifier = random::<48>()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = random::<32>()?;
        let nonce = random::<32>()?;
        ensure!(
            nonce != state && nonce.as_str() != challenge && state.as_str() != challenge,
            FAILED
        );
        let mut url = Url::parse(authorize).map_err(|_| anyhow!(FAILED))?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect.as_str()),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("plan", "generic"),
            ("referrer", "variant1-dev"),
        ]);
        Ok(Pending {
            provider: self,
            token,
            callback,
            redirect,
            verifier,
            challenge,
            state,
            url: Zeroizing::new(String::from(url)),
            deadline: Instant::now() + LIFETIME,
        })
    }
}

pub(in crate::credentials::subscription) struct Pending {
    provider: Provider,
    token: &'static str,
    callback: Callback,
    redirect: String,
    verifier: Zeroizing<String>,
    challenge: String,
    state: Zeroizing<String>,
    url: Zeroizing<String>,
    deadline: Instant,
}

impl Pending {
    pub(in crate::credentials::subscription) async fn start() -> Result<Self> {
        Provider::new()?.begin().await
    }

    pub(in crate::credentials::subscription) fn url(&self) -> &str {
        &self.url
    }

    pub(in crate::credentials::subscription) fn expires(&self) -> u64 {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    }

    pub(super) async fn poll(self, current: impl Fn() -> bool + Send) -> Result<Reply> {
        let deadline = self.deadline;
        ensure!(Instant::now() < deadline, EXPIRED);
        timeout_at(deadline, async move {
            let code = self
                .callback
                .receive(&self.state)
                .await
                .map_err(|_| anyhow!(FAILED))?;
            ensure!(Instant::now() < deadline, EXPIRED);
            ensure!(
                (1..=4096).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_graphic()),
                FAILED
            );
            let body = form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &self.redirect),
                ("client_id", CLIENT_ID),
                ("code_verifier", &self.verifier),
                ("code_challenge", &self.challenge),
                ("code_challenge_method", "S256"),
            ]);
            let request = self
                .provider
                .client
                .post(self.provider.target(self.token)?)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body);
            ensure!(current(), FAILED);
            ensure!(Instant::now() < deadline, EXPIRED);
            let reply: Reply = read(request).await?;
            ensure!(
                current() && reply.error.is_none() && reply.error_description.is_none(),
                FAILED
            );
            ensure!(Instant::now() < deadline, EXPIRED);
            for text in [&reply.scope, &reply.account_id].into_iter().flatten() {
                ensure!(
                    !text.0.contains(code.as_str()) && !text.0.contains(self.verifier.as_str()),
                    FAILED
                );
            }
            Ok(reply)
        })
        .await
        .map_err(|_| anyhow!(EXPIRED))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Form, OriginalUri},
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use serde_json::{json, Value};
    use std::{
        collections::BTreeMap,
        net::SocketAddr,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
    };
    use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

    const CODE: &str = "fixture-code+/=";
    const SUCCESS: &str = "code=fixture-code%2B%2F%3D";
    const MARKER: &str = "fixture-sensitive-marker";
    type Fields = BTreeMap<String, String>;

    fn metadata() -> Value {
        json!({"issuer":"https://auth.x.ai","authorization_endpoint":AUTHORIZATION[2],"token_endpoint":ENDPOINT})
    }

    fn tokens() -> Response {
        Json(json!({"access_token":MARKER, "refresh_token":"fixture-rotate", "expires_in":7200}))
            .into_response()
    }

    fn rejected<T>(result: Result<T>) {
        let error = result.err().expect("unexpected authorization");
        let message = format!("{error:?} {error:#}");
        for private in [CODE, MARKER, "http", CLIENT_ID] {
            assert!(!message.contains(private));
        }
    }

    struct Fixture {
        addr: SocketAddr,
        gets: Arc<AtomicUsize>,
        forms: Arc<Mutex<Vec<Fields>>>,
        task: JoinHandle<()>,
    }

    impl Fixture {
        async fn open(
            discovery: impl Fn() -> Response + Sync + Send + Clone + 'static,
            exchange: impl Fn() -> Response + Sync + Send + Clone + 'static,
        ) -> Self {
            let gets = Arc::new(AtomicUsize::new(0));
            let requests = gets.clone();
            let forms = Arc::new(Mutex::new(Vec::new()));
            let posts = forms.clone();
            let app = Router::new()
                .route(
                    "/.well-known/openid-configuration",
                    get(
                        move |OriginalUri(uri): OriginalUri, headers: HeaderMap| async move {
                            assert!(uri.query().is_none());
                            assert_eq!(headers[header::ACCEPT], "application/json");
                            assert!(!headers.contains_key(header::AUTHORIZATION));
                            requests.fetch_add(1, Ordering::SeqCst);
                            discovery()
                        },
                    ),
                )
                .route(
                    "/oauth2/token",
                    post(
                        move |OriginalUri(uri): OriginalUri,
                              headers: HeaderMap,
                              Form(fields): Form<Fields>| async move {
                            assert!(uri.query().is_none());
                            assert_eq!(headers[header::ACCEPT], "application/json");
                            assert_eq!(
                                headers[header::CONTENT_TYPE],
                                "application/x-www-form-urlencoded"
                            );
                            assert!(!headers.contains_key(header::AUTHORIZATION));
                            posts.lock().unwrap().push(fields);
                            exchange()
                        },
                    ),
                );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                addr,
                gets,
                forms,
                task,
            }
        }

        async fn begin(&self) -> Result<Pending> {
            let mut provider = Provider::new()?;
            provider.local = Some(self.addr);
            provider.begin().await
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn consent(
        pending: Pending,
        query: &str,
        current: impl Fn() -> bool + Send,
    ) -> Result<Reply> {
        let callback = pending.callback.addr();
        assert!(callback.ip().is_loopback());
        let url = format!(
            "http://{callback}/callback?state={}&{query}",
            pending.state.as_str()
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let (result, http) = timeout(Duration::from_secs(4), async {
            tokio::join!(pending.poll(current), client.get(url).send())
        })
        .await
        .unwrap();
        assert_eq!(http.unwrap().status(), StatusCode::OK);
        result
    }

    #[test]
    fn discovery_allows_only_exact_trusted_urls() {
        let parse = |doc| {
            serde_json::from_value::<Discovery>(doc)
                .ok()
                .and_then(|d| d.endpoints().ok())
        };
        for auth in AUTHORIZATION {
            let mut doc = metadata();
            doc["authorization_endpoint"] = auth.into();
            assert_eq!(parse(doc.clone()), Some((auth, ENDPOINT)));
            doc["token_endpoint"] = ACCOUNT_TOKEN.into();
            doc["issuer"] = "https://accounts.x.ai".into();
            assert_eq!(parse(doc.clone()), Some((auth, ACCOUNT_TOKEN)));
            doc.as_object_mut().unwrap().remove("issuer");
            assert!(parse(doc.clone()).is_none());
            doc["token_endpoint"] = ENDPOINT.into();
            assert_eq!(parse(doc), Some((auth, ENDPOINT)));
        }
        for (field, bad) in [
            ("issuer", Value::Null),
            ("issuer", json!("https://invalid.x.ai")),
            ("issuer", json!("https://auth.x.ai@bad.invalid")),
            (
                "authorization_endpoint",
                json!("https://auth.x.ai/oauth2/auth?referrer=override"),
            ),
            (
                "authorization_endpoint",
                json!("https://accounts.x.ai/oauth2/authorize#token"),
            ),
            (
                "authorization_endpoint",
                json!("https://auth.x.ai:443/oauth2/auth"),
            ),
            (
                "authorization_endpoint",
                json!("https://auth.x.ai/oauth2/./auth"),
            ),
            ("token_endpoint", json!("https://api.x.ai/oauth2/token")),
            (
                "token_endpoint",
                json!("https://auth.x.ai.invalid/oauth2/token"),
            ),
            ("token_endpoint", json!("http://auth.x.ai/oauth2/token")),
            (
                "token_endpoint",
                json!("https://auth.x.ai/oauth2/token?test"),
            ),
            ("error_description", json!(MARKER)),
        ] {
            let mut doc = metadata();
            doc[field] = bad;
            assert!(parse(doc).is_none(), "{field}");
        }
    }

    #[tokio::test]
    async fn consent_url_matches_the_private_verifier_and_single_code_exchange() {
        let fixture = Fixture::open(|| Json(metadata()).into_response(), tokens).await;
        let pending = fixture.begin().await.unwrap();
        let url = Url::parse(pending.url()).unwrap();
        assert!(pending.url().starts_with(&format!("{}?", AUTHORIZATION[2])));
        assert!(!pending.url().contains(pending.verifier.as_str()));
        assert!(!pending.url().contains(CODE));
        assert!(pending.expires() > 0 && pending.expires() <= 300);
        assert_eq!(url.query_pairs().count(), 10);
        let fields: Fields = url.query_pairs().into_owned().collect();
        assert_eq!(fields["client_id"], CLIENT_ID);
        assert_eq!(
            fields["redirect_uri"],
            format!("http://{}/callback", pending.callback.addr())
        );
        assert_eq!(fields["scope"], SCOPE);
        assert_eq!(fields["response_type"], "code");
        assert_eq!(fields["code_challenge_method"], "S256");
        assert_eq!(fields["plan"], "generic");
        assert_eq!(fields["referrer"], "variant1-dev");
        for key in ["state", "nonce", "code_challenge"] {
            assert_eq!(fields[key].len(), 43);
            assert_eq!(URL_SAFE_NO_PAD.decode(&fields[key]).unwrap().len(), 32);
        }
        assert_ne!(fields["state"], fields["nonce"]);
        assert_ne!(fields["state"], fields["code_challenge"]);
        assert_ne!(fields["nonce"], fields["code_challenge"]);
        let second = fixture.begin().await.unwrap();
        for field in ["state", "nonce", "code_challenge"] {
            assert!(!second.url().contains(fields[field].as_str()));
        }
        drop(second);
        let reply = consent(pending, SUCCESS, || true).await.unwrap();
        assert_eq!(reply.access_token.0.as_str(), MARKER);
        assert_eq!(fixture.gets.load(Ordering::SeqCst), 2);
        let forms = fixture.forms.lock().unwrap();
        assert_eq!(forms.len(), 1);
        let form = &forms[0];
        assert_eq!(form.len(), 7);
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code"], CODE);
        for name in [
            "client_id",
            "redirect_uri",
            "code_challenge",
            "code_challenge_method",
        ] {
            assert_eq!(form[name], fields[name]);
        }
        assert_eq!(form["code_verifier"].len(), 64);
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
            fields["code_challenge"]
        );
    }

    #[tokio::test]
    async fn cancelled_denied_or_stale_approval_cannot_exchange_any_code() {
        let fixture = Fixture::open(|| Json(metadata()).into_response(), tokens).await;
        let denied = fixture.begin().await.unwrap();
        rejected(
            consent(
                denied,
                "error=access_denied&error_description=fixture-sensitive-marker",
                || true,
            )
            .await,
        );
        let stale = fixture.begin().await.unwrap();
        rejected(consent(stale, SUCCESS, || false).await);
        let mut expired = fixture.begin().await.unwrap();
        let addr = expired.callback.addr();
        expired.deadline = Instant::now();
        assert_eq!(expired.expires(), 0);
        rejected(expired.poll(|| true).await);
        drop(std::net::TcpListener::bind(addr).unwrap());
        let mut waiting = fixture.begin().await.unwrap();
        let addr = waiting.callback.addr();
        waiting.deadline = Instant::now() + Duration::from_millis(10);
        rejected(waiting.poll(|| true).await);
        drop(std::net::TcpListener::bind(addr).unwrap());
        let cancelled = fixture.begin().await.unwrap();
        let addr = cancelled.callback.addr();
        let poll = tokio::spawn(cancelled.poll(|| true));
        tokio::task::yield_now().await;
        poll.abort();
        assert!(poll.await.is_err());
        drop(std::net::TcpListener::bind(addr).unwrap());
        assert!(fixture.forms.lock().unwrap().is_empty());
        let stale = fixture.begin().await.unwrap();
        let checks = AtomicUsize::new(0);
        rejected(
            consent(stale, SUCCESS, || {
                checks.fetch_add(1, Ordering::SeqCst) == 0
            })
            .await,
        );
        assert_eq!(fixture.forms.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn discovery_and_exchange_are_bounded_and_never_redirect_or_retry() {
        let bad = |idx| match idx {
            0 => (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "/oauth2/token")],
                MARKER,
            )
                .into_response(),
            1 => (StatusCode::SERVICE_UNAVAILABLE, MARKER).into_response(),
            2 => Json(json!({"access_token":MARKER,"padding":"x".repeat(LIMIT)})).into_response(),
            3 => Json(json!({"access_token":MARKER,"error_description":MARKER})).into_response(),
            4 => r#"{"access_token":"duplicate","access_token":"other"}"#.into_response(),
            _ => Json(json!({"access_token":MARKER,"scope":CODE})).into_response(),
        };
        for idx in 0..6 {
            let invalid = Fixture::open(move || bad(idx), tokens).await;
            rejected(invalid.begin().await);
            assert_eq!(invalid.gets.load(Ordering::SeqCst), 1);
            assert!(invalid.forms.lock().unwrap().is_empty());
            let invalid =
                Fixture::open(|| Json(metadata()).into_response(), move || bad(idx)).await;
            let pending = invalid.begin().await.unwrap();
            rejected(consent(pending, SUCCESS, || true).await);
            assert_eq!(invalid.gets.load(Ordering::SeqCst), 1);
            assert_eq!(invalid.forms.lock().unwrap().len(), 1);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scoped_sign_in_seals_the_reply_and_rechecks_the_store_before_exchange() {
        use crate::credentials::subscription::{self, Account, Grant};
        let fixture = Fixture::open(|| Json(metadata()).into_response(), tokens).await;
        for replaced in [false, true] {
            let (_dir, key) = super::super::tests::vault();
            let account = Account::open("xai", &key).unwrap();
            let grant = fixture.begin().await.unwrap();
            let url = format!(
                "http://{}/callback?state={}&{SUCCESS}",
                grant.callback.addr(),
                grant.state.as_str()
            );
            let token = subscription::Pending {
                account,
                grant: Grant::Personal(Box::new(grant)),
            };
            let (display, code, expiry) = token.verification();
            assert!(
                display.starts_with(AUTHORIZATION[2])
                    && code.is_empty()
                    && (1..=300).contains(&expiry)
            );
            let client = Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap();
            if replaced {
                std::fs::write(&key, fernet::Fernet::generate_key()).unwrap();
            }
            let (change, response) =
                tokio::join!(token.poll_checked(|| true), client.get(url).send());
            assert_eq!(response.unwrap().status(), StatusCode::OK);
            if replaced {
                rejected(change);
            } else {
                let row = change.unwrap().finish("xai").unwrap();
                assert!(subscription::active(
                    "xai",
                    &row,
                    subscription::now().unwrap()
                ));
                assert!(!row.to_string().contains(MARKER));
                assert!(subscription::sealed(&row["refresh_token"]));
            }
            assert_eq!(fixture.forms.lock().unwrap().len(), 1);
        }
    }
}
