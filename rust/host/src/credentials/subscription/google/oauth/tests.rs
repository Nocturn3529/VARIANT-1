use super::*;
use axum::{
    extract::OriginalUri,
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};

const ID: &str = "12345-synthetic.apps.googleusercontent.com";
const SECRET: &str = "synthetic-secret+/=&";
const ACCESS: &str = "synthetic-access";
const REFRESH: &str = "synthetic-refresh+/=&";
const CODE: &str = "4/private-code+=";
const ENCODED: &str = "4%2Fprivate-code%2B%3D";

type Fields = BTreeMap<String, String>;

struct Record {
    path: String,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
}

struct Fixture {
    client: Client,
    seen: Arc<Mutex<Vec<Record>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(answer: impl Fn(usize) -> Response + Clone + Send + Sync + 'static) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let records = seen.clone();
    let app = Router::new().route(
        "/{*path}",
        any(
            move |OriginalUri(path): OriginalUri,
                  method: Method,
                  headers: HeaderMap,
                  body: Bytes| async move {
                let mut rows = records.lock().unwrap();
                rows.push(Record {
                    path: path.to_string(),
                    method,
                    headers,
                    body,
                });
                answer(rows.len() - 1)
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::fixture(ID, SECRET, listener.local_addr().unwrap()).unwrap();
    let task = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    Fixture { client, seen, task }
}

fn authorized() -> Value {
    json!({"access_token":ACCESS,"refresh_token":REFRESH,"token_type":"Bearer","expires_in":3600})
}

fn fields(url: &Url) -> Fields {
    let entries: Fields = url.query_pairs().into_owned().collect();
    assert_eq!(entries.len(), url.query_pairs().count());
    entries
}

fn redirect(grant: &Grant) -> (SocketAddr, Fields) {
    let url = Url::parse(grant.url()).unwrap();
    assert!(grant.url().starts_with(&format!("{AUTHORIZE}?")));
    let values = fields(&url);
    let address: SocketAddr = values["redirect_uri"]
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/oauth-callback")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(address.ip(), std::net::Ipv4Addr::LOCALHOST);
    assert!(address.port() >= 1024);
    (address, values)
}

fn reject<T>(result: Result<T>) {
    let Err(error) = result else {
        panic!("unexpected authorization")
    };
    let message = format!("{error:?} {error:#}");
    for marker in [
        ID, SECRET, ACCESS, REFRESH, CODE, ENCODED, "http://", "https://",
    ] {
        assert!(!message.contains(marker));
    }
}

fn request(address: SocketAddr, query: &str) -> String {
    format!("GET /oauth-callback?{query} HTTP/1.1\r\nHost: {address}\r\n\r\n")
}

async fn send(address: SocketAddr, request: &str, status: u16) {
    let response = timeout(Duration::from_secs(4), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let (a, b) = request.as_bytes().split_at(request.len() - 2);
        stream.write_all(a).await.unwrap();
        tokio::task::yield_now().await;
        stream.write_all(b).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap();
    assert!(response.starts_with(&format!("HTTP/1.1 {status} ")));
    assert!(response.contains("Cache-Control: no-store"));
    assert!(response.contains("Referrer-Policy: no-referrer"));
    assert!(response.contains("Content-Security-Policy: default-src 'none'"));
    for marker in [
        "state=", "code=", ENCODED, CODE, ID, SECRET, ACCESS, REFRESH,
    ] {
        assert!(!response.contains(marker));
    }
}

#[test]
fn rejects_unconfigured_and_confused_client_material_before_start() {
    assert_eq!(TOKEN, "https://oauth2.googleapis.com/token");
    assert_eq!(AUTHORIZE, "https://accounts.google.com/o/oauth2/v2/auth");
    assert_eq!(Client::new(ID, SECRET).unwrap().id(), ID);
    for id in [
        "",
        ".apps.googleusercontent.com",
        "client",
        "cl.ient.apps.googleusercontent.com",
        "x.apps.googleusercontent.com.invalid",
        "x/apps.googleusercontent.com",
        "id%20.apps.googleusercontent.com",
        "id\n.apps.googleusercontent.com",
    ] {
        assert!(!valid_id(id));
        reject(Client::new(id, SECRET));
    }
    for secret in ["", "xyz", "a b", "\n", ID, "synthetic", &"x".repeat(4097)] {
        reject(Client::new(ID, secret));
    }
    for address in [
        "127.0.0.1:0",
        "127.0.0.1:80",
        "192.0.2.1:43210",
        "[::1]:43210",
    ] {
        reject(Client::fixture(ID, SECRET, address.parse().unwrap()));
    }
}

#[tokio::test]
async fn exact_consent_pkce_exchange_and_refresh_never_expose_secrets() {
    let server = fixture(|i| match i {
        0 => Json(authorized()).into_response(),
        1 => Json(json!({"access_token":"replacement","expires_in":"1800"})).into_response(),
        2 => Json(json!({"access_token":"new-access","refresh_token":"rotated","expires_in":3600}))
            .into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    })
    .await;
    let grant = server.client.clone().start().await.unwrap();
    let (address, auth) = redirect(&grant);
    assert!((1..=600).contains(&grant.expires()));
    assert_eq!(auth.len(), 9);
    assert_eq!(auth["client_id"], ID);
    assert_eq!(auth["response_type"], "code");
    assert_eq!(auth["scope"], SCOPES);
    assert_eq!(auth["access_type"], "offline");
    assert_eq!(auth["prompt"], "consent select_account");
    assert_eq!(auth["code_challenge_method"], "S256");
    assert_eq!(URL_SAFE_NO_PAD.decode(&auth["state"]).unwrap().len(), 32);
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(&auth["code_challenge"])
            .unwrap()
            .len(),
        32
    );
    assert_ne!(auth["state"], auth["code_challenge"]);
    for private in [
        SECRET,
        grant.verifier.as_str(),
        "client_secret",
        "code_verifier",
        "synthetic-secret",
    ] {
        assert!(!grant.url().contains(private));
    }
    assert!(server.seen.lock().unwrap().is_empty());
    let callback = request(address, &format!("state={}&code={ENCODED}&iss=https%3A%2F%2Faccounts.google.com&authuser=0&prompt=consent&scope={}", auth["state"], SCOPES.replace(' ', "+")))
        .replace("Host:", "Origin: https://accounts.google.com\r\nReferer: https://accounts.google.com/\r\nSec-Fetch-Mode: navigate\r\nHost:");
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (issued, ()) = tokio::join!(grant.authorize(|| true), send(address, &callback, 200));
    let tokens = issued.unwrap();
    assert!(TcpStream::connect(address).await.is_err());
    assert_eq!(tokens.access_token.as_str(), ACCESS);
    assert_eq!(tokens.refresh_token.as_str(), REFRESH);
    assert_eq!(tokens.scope, SCOPES);
    assert!(tokens.expires_at >= start + 3600);
    let refreshed = server
        .client
        .refresh(&tokens.refresh_token, SCOPES)
        .await
        .unwrap();
    assert_eq!(refreshed.access_token.as_str(), "replacement");
    assert_eq!(refreshed.refresh_token.as_str(), REFRESH);
    let rotated = server
        .client
        .refresh(&refreshed.refresh_token, SCOPES)
        .await
        .unwrap();
    assert_eq!(rotated.refresh_token.as_str(), "rotated");

    let rows = server.seen.lock().unwrap();
    assert_eq!(rows.len(), 3);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.method, Method::POST);
        assert_eq!(row.path, "/token");
        assert_eq!(
            row.headers[header::CONTENT_TYPE],
            "application/x-www-form-urlencoded"
        );
        assert_eq!(row.headers[header::ACCEPT], "application/json");
        assert!(!row.headers.contains_key(header::AUTHORIZATION));
        let encoded = std::str::from_utf8(&row.body).unwrap();
        let form = fields(&Url::parse(&format!("http://127.0.0.1/?{encoded}")).unwrap());
        assert_eq!(form["client_id"], ID);
        assert_eq!(form["client_secret"], SECRET);
        if index == 0 {
            assert_eq!(form.len(), 6);
            assert_eq!(form["grant_type"], "authorization_code");
            assert_eq!(form["redirect_uri"], auth["redirect_uri"]);
            assert_eq!(form["code"], CODE);
            assert_eq!(
                URL_SAFE_NO_PAD
                    .decode(&form["code_verifier"])
                    .unwrap()
                    .len(),
                64
            );
            assert_eq!(
                URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
                auth["code_challenge"]
            );
        } else {
            assert_eq!(form.len(), 4);
            assert_eq!(form["grant_type"], "refresh_token");
            assert_eq!(form["refresh_token"], REFRESH);
        }
    }
}

#[tokio::test]
async fn malformed_and_foreign_callbacks_do_not_consume_consent() {
    let server = fixture(|_| Json(authorized()).into_response()).await;
    let grant = server.client.clone().start().await.unwrap();
    let (address, auth) = redirect(&grant);
    let state = &auth["state"];
    let valid = request(address, &format!("state={state}&code={ENCODED}"));
    let browser = async {
        let _half_read = TcpStream::connect(address).await.unwrap();
        for changed in [
            valid.replace(state, "unknown"),
            valid.replace("GET ", "POST "),
            valid.replace("/oauth-callback", "/oauth-callback/"),
            valid.replace("/oauth-callback", "/callback"),
            valid.replace("127.0.0.1", "localhost"),
            valid.replace(&address.to_string(), "127.0.0.1:80"),
            valid.replace("Host:", &format!("Host: {address}\r\nHost:")),
            valid.replace(
                "Host:",
                "Origin: https://accounts.google.com.invalid\r\nHost:",
            ),
            valid.replace(
                "Host:",
                "Referer: https://accounts.google.com@other.invalid/\r\nHost:",
            ),
            valid.replace("Host:", "X-Forwarded-Host: localhost\r\nHost:"),
            valid.replace("Host:", "Transfer-Encoding: chunked\r\nHost:"),
            valid.replace("Host:", "Content-Length: 1\r\nHost:"),
            valid.replace(" HTTP/", "#fragment HTTP/"),
            valid.replace(" HTTP/", "&iss=https://other.invalid HTTP/"),
            valid.replace(" HTTP/", "&scope=other HTTP/"),
            valid.replace(" HTTP/", "&error=access_denied HTTP/"),
            valid.replace(" HTTP/", "&code=other HTTP/"),
            valid.replace(" HTTP/", &format!("&state={state} HTTP/")),
            valid.replace(" HTTP/", "&%63ode=other HTTP/"),
            valid.replace(ENCODED, "%00"),
            valid.replace(ENCODED, "%GG"),
            valid.replace(ENCODED, "a%26code%3Db"),
            valid.replace(ENCODED, &"x".repeat(4097)),
        ] {
            send(address, &changed, 400).await;
            assert!(server.seen.lock().unwrap().is_empty());
        }
        send(address, &valid, 200).await;
    };
    let (tokens, ()) = tokio::join!(grant.authorize(|| true), browser);
    assert!(tokens.is_ok());
    assert_eq!(server.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn authenticated_denial_timeout_and_dropped_future_release_the_listener() {
    let server = fixture(|_| Json(authorized()).into_response()).await;
    let grant = server.client.clone().start().await.unwrap();
    let (address, auth) = redirect(&grant);
    let declined = request(
        address,
        &format!(
            "state={}&error=access_denied&error_description=private",
            auth["state"]
        ),
    );
    let (result, ()) = tokio::join!(grant.authorize(|| true), send(address, &declined, 400));
    reject(result);
    assert!(TcpStream::connect(address).await.is_err());
    let mut expired = server.client.clone().start().await.unwrap();
    let (address, second) = redirect(&expired);
    assert_ne!(auth["state"], second["state"]);
    assert_ne!(auth["code_challenge"], second["code_challenge"]);
    expired.deadline = Instant::now();
    assert_eq!(expired.expires(), 0);
    reject(expired.authorize(|| true).await);
    assert!(TcpStream::connect(address).await.is_err());
    let abandoned = server.client.clone().start().await.unwrap();
    let (address, _) = redirect(&abandoned);
    assert!(
        timeout(Duration::from_millis(10), abandoned.authorize(|| true))
            .await
            .is_err()
    );
    assert!(TcpStream::connect(address).await.is_err());
    assert!(server.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ownership_checked_before_and_after_a_single_exchange() {
    let owner = Arc::new(AtomicBool::new(true));
    let retire = owner.clone();
    let server = fixture(move |_| {
        retire.store(false, Ordering::SeqCst);
        Json(authorized()).into_response()
    })
    .await;
    let stale = server.client.clone().start().await.unwrap();
    let (address, _) = redirect(&stale);
    reject(stale.authorize(|| false).await);
    assert!(TcpStream::connect(address).await.is_err());
    let mut changed = server.client.clone().start().await.unwrap();
    let (address, _) = redirect(&changed);
    changed.redirect = "http://127.0.0.1:80/oauth-callback".into();
    reject(changed.authorize(|| true).await);
    assert!(TcpStream::connect(address).await.is_err());
    let waiting = server.client.clone().start().await.unwrap();
    let (address, _) = redirect(&waiting);
    let mut active = Box::pin(waiting.authorize(|| owner.load(Ordering::SeqCst)));
    assert!(timeout(Duration::from_millis(10), active.as_mut())
        .await
        .is_err());
    owner.store(false, Ordering::SeqCst);
    reject(timeout(Duration::from_secs(3), active).await.unwrap());
    assert!(TcpStream::connect(address).await.is_err());
    owner.store(true, Ordering::SeqCst);
    assert!(server.seen.lock().unwrap().is_empty());
    let grant = server.client.clone().start().await.unwrap();
    let (address, auth) = redirect(&grant);
    let callback = request(address, &format!("state={}&code={ENCODED}", auth["state"]));
    let (result, ()) = tokio::join!(
        grant.authorize(|| owner.load(Ordering::SeqCst)),
        send(address, &callback, 200)
    );
    reject(result);
    assert!(TcpStream::connect(address).await.is_err());
    assert_eq!(server.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn busy_loopback_port_falls_back_to_an_owned_ephemeral_listener() {
    reject(Callback::bind(80).await);
    let existing = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = existing.local_addr().unwrap();
    let callback = Callback::bind(address.port()).await.unwrap();
    let url = Url::parse(&callback.redirect()).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert_eq!(url.path(), "/oauth-callback");
    assert!(url.port().is_some_and(|port| port >= 1024));
    assert_ne!(url.port(), Some(address.port()));
}

#[test]
fn only_positive_bearer_grants_with_requested_scopes_and_refresh_can_publish() {
    let client = Client::new(ID, SECRET).unwrap();
    let accept = |value| {
        let reply: Reply = serde_json::from_value(value).map_err(|_| anyhow!(INVALID))?;
        reply.tokens(&client, None)
    };
    let requested: Vec<_> = SCOPES.split(' ').collect();
    assert_eq!(requested.len(), 5);
    let mut subset = authorized();
    subset["scope"] = json!(format!("{} {}", requested[2], requested[0]));
    assert_eq!(
        accept(subset).unwrap().scope,
        format!("{} {}", requested[0], requested[2])
    );
    let mut omitted = authorized();
    omitted.as_object_mut().unwrap().remove("refresh_token");
    reject(accept(omitted));
    for (field, value) in [
        ("error", json!(SECRET)),
        ("error_description", json!(ACCESS)),
        ("token_type", json!("Basic")),
        ("token_type", Value::Null),
        ("expires_in", json!(0)),
        ("expires_in", json!("-1")),
        ("expires_in", json!(u64::MAX)),
        ("client_id", json!("different.apps.googleusercontent.com")),
        ("iss", json!("https://other.invalid")),
        ("access_token", json!("new")),
        ("refresh_token", json!("abc")),
        ("access_token", json!(SECRET)),
        ("access_token", json!(REFRESH)),
        ("access_token", json!("header\ninjection")),
        ("refresh_token", json!("")),
        ("refresh_token", Value::Null),
        ("scope", json!("")),
        ("scope", json!(format!("{} {}", requested[0], requested[0]))),
        ("scope", json!(format!("{SCOPES} wider"))),
        ("scope", Value::Null),
    ] {
        let mut reply = authorized();
        reply[field] = value;
        reject(accept(reply));
    }
}

#[tokio::test]
async fn untrusted_status_redirects_and_oversized_token_replies_never_retry() {
    let server = fixture(|index| match index {
        0 => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/unauthorized")],
        )
            .into_response(),
        1 => (StatusCode::BAD_REQUEST, Json(json!({"error":SECRET}))).into_response(),
        2 => {
            let mut raw = authorized();
            raw["extra"] = json!("x".repeat(LIMIT));
            Json(raw).into_response()
        }
        3 => authorized()
            .to_string()
            .replacen('{', r#"{"access_token":"other","#, 1)
            .into_response(),
        4 => Json(json!([
            ACCESS, REFRESH, 3600, SCOPES, "Bearer", ISSUER, ID, null, null
        ]))
        .into_response(),
        _ => Json(authorized()).into_response(),
    })
    .await;
    for bad in ["", "line\nbreak", SECRET] {
        reject(server.client.refresh(bad, SCOPES).await);
    }
    assert!(server.seen.lock().unwrap().is_empty());
    for count in 1..=5 {
        reject(server.client.refresh(REFRESH, SCOPES).await);
        assert_eq!(server.seen.lock().unwrap().len(), count);
    }
}

#[test]
fn refresh_scope_can_only_narrow_the_last_verified_grant() {
    let client = Client::new(ID, SECRET).unwrap();
    let subset = SCOPES.split(' ').next().unwrap();
    let mut reply = authorized();
    let issued: Reply = serde_json::from_value(reply.clone()).unwrap();
    assert_eq!(
        issued
            .tokens(&client, Some(("test-grant", subset)))
            .unwrap()
            .scope,
        subset
    );
    reply["scope"] = SCOPES.into();
    let changed: Reply = serde_json::from_value(reply).unwrap();
    reject(changed.tokens(&client, Some(("test-grant", subset))));
}
