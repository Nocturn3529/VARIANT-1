use super::{ChatClient, ChatProfile, Endpoint, PreparedChatRequest};
use anyhow::{ensure, Context, Result};
use futures_util::future::Either;
use reqwest::{
    header::{ACCEPT, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING, UPGRADE},
    Client, Response, StatusCode, Version,
};
use serde::{
    de::{value::MapAccessDeserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{
    collections::HashSet,
    fmt,
    future::{ready, Ready},
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::sync::watch;
use tower::{BoxError, Layer, Service};
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "The selected local server could not be verified.";
const LIMIT: usize = 1024 * 1024;
const PROBE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum State {
    Initial,
    Connected,
    Revoked,
}

#[derive(Clone)]
pub(super) struct Guard {
    connection: SingleConnection,
    url: Arc<str>,
    model: Arc<str>,
}

impl Guard {
    fn new(profile: &ChatProfile) -> Self {
        Self {
            connection: SingleConnection::new(),
            url: profile.url().into(),
            model: profile.model().into(),
        }
    }

    pub(super) fn live(&self) -> bool {
        self.connection.live()
    }

    pub(super) fn revoke(&self) {
        self.connection.revoke();
    }

    pub(super) async fn revoked(&self) {
        self.connection.revoked().await;
    }

    pub(super) fn validate(&self, request: &PreparedChatRequest) -> bool {
        self.live()
            && request.endpoint == Endpoint::Local
            && request.url == self.url.as_ref()
            && request.headers.len() == 1
            && request
                .headers
                .get(CONTENT_TYPE)
                .is_some_and(|v| v == "application/json")
            && request.payload["model"] == self.model.as_ref()
            && request.payload["stream"] == true
            && request.payload.get("reasoning_budget").is_none()
            && request.payload.get("chat_template_kwargs").is_none()
    }
}

#[derive(Clone)]
pub(super) struct SingleConnection {
    state: watch::Sender<State>,
}

impl SingleConnection {
    pub(super) fn new() -> Self {
        Self {
            state: watch::channel(State::Initial).0,
        }
    }

    pub(super) fn live(&self) -> bool {
        *self.state.borrow() == State::Connected
    }

    pub(super) async fn revoked(&self) {
        let mut changes = self.state.subscribe();
        let _ = changes.wait_for(|s| *s == State::Revoked).await;
    }

    pub(super) fn revoke(&self) {
        self.state.send_replace(State::Revoked);
    }

    pub(super) fn client(&self) -> Result<Client> {
        Client::builder()
            .no_proxy()
            .no_gzip()
            .no_deflate()
            .no_brotli()
            .no_zstd()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_only()
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(None)
            .connect_timeout(PROBE)
            .read_timeout(Duration::from_secs(180))
            .connector_layer(self.clone())
            .build()
            .ok()
            .context(UNAVAILABLE)
    }
}

#[derive(Clone)]
pub(super) struct Connector<S> {
    guard: SingleConnection,
    inner: S,
}

impl<S> Layer<S> for SingleConnection {
    type Service = Connector<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Connector {
            guard: self.clone(),
            inner,
        }
    }
}

impl<S, T> Service<T> for Connector<S>
where
    S: Service<T, Error = BoxError>,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Either<S::Future, Ready<Result<S::Response, BoxError>>>;

    fn poll_ready(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<(), BoxError>> {
        if *self.guard.state.borrow() == State::Initial {
            self.inner.poll_ready(cx)
        } else {
            Poll::Ready(Ok(()))
        }
    }

    fn call(&mut self, target: T) -> Self::Future {
        let first = self.guard.state.send_if_modified(|state| {
            if *state != State::Initial {
                return false;
            }
            *state = State::Connected;
            true
        });
        if !first {
            self.guard.revoke();
            return Either::Right(ready(Err(UNAVAILABLE.into())));
        }
        Either::Left(self.inner.call(target))
    }
}

fn address(base: &str) -> Option<SocketAddr> {
    let port = base
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/v1")?;
    let number = port.parse::<u16>().ok()?;
    (number > 0 && port == number.to_string()).then(|| (Ipv4Addr::LOCALHOST, number).into())
}

#[derive(Deserialize)]
struct Listing {
    object: Option<String>,
    error: Option<IgnoredAny>,
    #[serde(default)]
    has_more: bool,
    #[serde(deserialize_with = "names")]
    data: HashSet<String>,
}

struct Row(String);

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entry;
        impl<'de> Visitor<'de> for Entry {
            type Value = Row;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a model ID or model object")
            }

            fn visit_str<E>(self, value: &str) -> Result<Row, E> {
                Ok(Row(value.to_owned()))
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Row, M::Error> {
                #[derive(Deserialize)]
                struct Model {
                    id: String,
                    object: Option<String>,
                    error: Option<IgnoredAny>,
                }
                let model = Model::deserialize(MapAccessDeserializer::new(map))?;
                if model.error.is_some() || model.object.is_some_and(|v| v != "model") {
                    return Err(M::Error::custom(UNAVAILABLE));
                }
                Ok(Row(model.id))
            }
        }
        deserializer.deserialize_any(Entry)
    }
}

fn names<'de, D: Deserializer<'de>>(d: D) -> Result<HashSet<String>, D::Error> {
    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = HashSet<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded list of local models")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
            let mut names = HashSet::new();
            let mut folded = HashSet::new();
            while let Some(Row(id)) = rows.next_element::<Row>()? {
                if names.len() >= 4096
                    || !LocalAttachment::valid_model(&id)
                    || !folded.insert(id.to_ascii_lowercase())
                {
                    return Err(A::Error::custom(UNAVAILABLE));
                }
                names.insert(id);
            }
            Ok(names)
        }
    }
    d.deserialize_seq(Rows)
}

fn advertised(bytes: &[u8], model: &str) -> bool {
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return false;
    }
    serde_json::from_slice::<Listing>(bytes).is_ok_and(|listing| {
        listing.object.as_deref().is_none_or(|v| v == "list")
            && listing.error.is_none()
            && !listing.has_more
            && listing.data.contains(model)
    })
}

pub(super) fn reusable(response: &Response, limit: usize) -> bool {
    let headers = response.headers();
    let length = headers.contains_key(CONTENT_LENGTH);
    let chunked = headers.contains_key(TRANSFER_ENCODING);
    response.status() == StatusCode::OK
        && response.version() == Version::HTTP_11
        && !headers.contains_key(UPGRADE)
        && !headers.contains_key("proxy-connection")
        && headers
            .get_all(CONNECTION)
            .iter()
            .all(|value| value.as_bytes().eq_ignore_ascii_case(b"keep-alive"))
        && length != chunked
        && if length {
            headers.get_all(CONTENT_LENGTH).iter().count() == 1
                && response.content_length().is_some_and(|n| n <= limit as u64)
        } else {
            headers.get_all(TRANSFER_ENCODING).iter().count() == 1
                && headers[TRANSFER_ENCODING]
                    .as_bytes()
                    .eq_ignore_ascii_case(b"chunked")
        }
}

async fn listing(client: &Client, base: &str, address: SocketAddr, model: &str) -> Result<()> {
    let mut response = client
        .get(format!("{base}/models"))
        .header(ACCEPT, "application/json")
        .header(CONNECTION, "keep-alive")
        .send()
        .await
        .ok()
        .context(UNAVAILABLE)?;
    ensure!(
        response.remote_addr() == Some(address) && reusable(&response, LIMIT),
        UNAVAILABLE
    );
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.ok().context(UNAVAILABLE)? {
        ensure!(chunk.len() <= LIMIT - bytes.len(), UNAVAILABLE);
        bytes.extend_from_slice(&chunk);
    }
    ensure!(advertised(&bytes, model), UNAVAILABLE);
    tokio::task::yield_now().await;
    Ok(())
}

pub struct LocalAttachment {
    guard: Guard,
    profile: ChatProfile,
    client: ChatClient,
}

impl LocalAttachment {
    pub fn qualified(profile: &ChatProfile, settings: &serde_json::Value) -> bool {
        profile.endpoint() == Endpoint::Local
            && super::catalog::rules(settings).is_ok_and(|rules| {
                super::catalog::qualified(&rules, "local", profile.model(), profile.adapter())
            })
    }

    pub fn valid_model(model: &str) -> bool {
        (1..=256).contains(&model.len())
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/+-".contains(&b))
            && model
                .split(['/', ':'])
                .all(|s| !matches!(s, "" | "." | ".."))
    }

    pub async fn connect(base: &str, model: &str, runtime: &str) -> Result<Self> {
        let address = address(base).context(UNAVAILABLE)?;
        ensure!(Self::valid_model(model), UNAVAILABLE);
        let profile = ChatProfile::local(base, model, None)
            .and_then(|p| p.with_local_runtime(runtime))
            .ok()
            .context(UNAVAILABLE)?;
        let guard = Guard::new(&profile);
        let client = guard.connection.client()?;
        tokio::time::timeout(PROBE, listing(&client, base, address, model))
            .await
            .ok()
            .context(UNAVAILABLE)??;
        ensure!(guard.live(), UNAVAILABLE);
        Ok(Self {
            client: ChatClient::restricted(client, guard.clone()),
            guard,
            profile,
        })
    }

    pub fn profile(&self) -> &ChatProfile {
        &self.profile
    }

    pub fn client(&self) -> &ChatClient {
        &self.client
    }

    pub fn live(&self) -> bool {
        self.guard.live()
    }

    pub fn revoke(&self) {
        self.guard.revoke();
    }

    pub async fn revoked(&self) {
        self.guard.revoked().await;
    }
}

impl Drop for LocalAttachment {
    fn drop(&mut self) {
        self.revoke();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ChatOptions, ResponseError};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    const MODEL: &str = "org/model-1";
    const DATA: &str =
        r#"{"object":"list","data":["second",{"id":"org/model-1","object":"model"}]}"#;
    const SSE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    const SHORT: Duration = Duration::from_secs(3);

    #[test]
    fn exact_loopback_model_and_adapter_qualification() {
        let base = "http://127.0.0.1:8123/v1";
        assert_eq!(address(base).unwrap().port(), 8123);
        for bad in [
            "http://localhost:8123/v1",
            "https://127.0.0.1:8123/v1",
            "http://127.0.0.1:0/v1",
            "http://127.0.0.1:08123/v1",
            "http://127.0.0.1:8123/v1/",
            "http://127.0.0.1:8123/v1?",
            "http://u@127.0.0.1:8123/v1",
            "http://127.0.0.2:8123/v1",
        ] {
            assert!(address(bad).is_none());
        }
        for bad in [
            "", "../name", "a/.", "a//b", "a:b:", "x?y", "a b", "bad\n", "a@b",
        ] {
            assert!(!LocalAttachment::valid_model(bad));
        }
        assert!(LocalAttachment::valid_model("org/m_3.2+Q:16"));
        assert!(LocalAttachment::valid_model(&"a".repeat(256)));
        assert!(!LocalAttachment::valid_model(&"a".repeat(257)));
        let settings = json!({"action_surface":{"support_matrix":[{
            "profile":"trusted-local.v1","provider":"local","model":MODEL,
            "adapter":"mlx.openai_chat_completions","status":"developer"
        }]}});
        let profile = ChatProfile::local(base, MODEL, None).unwrap();
        assert!(!LocalAttachment::qualified(&profile, &settings));
        let mlx = profile.with_local_runtime("mlx").unwrap();
        assert!(LocalAttachment::qualified(&mlx, &settings));
        assert!(!LocalAttachment::qualified(&mlx, &Value::Null));
    }

    #[test]
    fn listing_requires_a_unique_exact_advertisement() {
        assert!(advertised(DATA.as_bytes(), MODEL));
        assert!(advertised(DATA.as_bytes(), "second"));
        assert!(!advertised(DATA.as_bytes(), "Org/model-1"));
        for bad in [
            r#"[null,null,false,["second"]]"#,
            r#"{"data":[["second",null,null]]}"#,
            r#"{"data":[]}"#,
            r#"{"data":["other"]}"#,
            r#"{"data":["second","second"]}"#,
            r#"{"data":["second",{"id":"Second"}]}"#,
            r#"{"data":["second"],"data":["second"]}"#,
            r#"{"data":[{"id":"second","id":"second"}]}"#,
            r#"{"data":[{"id":"second","error":"hidden"}]}"#,
            r#"{"data":["second",null]}"#,
            r#"{"data":["second",{"id":42}]}"#,
            r#"{"data":["second"],"error":{"message":"hidden"}}"#,
            r#"{"data":["second"],"has_more":true}"#,
            r#"{"data":["second"]}{}"#,
        ] {
            assert!(!advertised(bad.as_bytes(), "second"), "{bad}");
        }
    }

    fn request(profile: &ChatProfile) -> PreparedChatRequest {
        profile
            .prepare(
                &[json!({"role":"user","content":"synthetic"})],
                &ChatOptions::default(),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn exhausted_connector_never_delegates_and_retires_every_clone() {
        let profile = ChatProfile::local("http://127.0.0.1:8123/v1", MODEL, None).unwrap();
        let guard = Guard::new(&profile);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut service = guard.connection.layer(tower::service_fn({
            let calls = calls.clone();
            move |()| {
                calls.fetch_add(1, Ordering::Relaxed);
                ready(Ok::<_, BoxError>(()))
            }
        }));
        let mut clone = service.clone();
        service.call(()).await.unwrap();
        assert!(guard.validate(&request(&profile)));
        let mut changed = request(&profile);
        changed.payload["model"] = "different".into();
        assert!(!guard.validate(&changed));
        let mut changed = request(&profile);
        changed.url.push('/');
        assert!(!guard.validate(&changed));
        let keyed = profile.clone().with_bearer("synthetic").unwrap();
        assert!(!guard.validate(&request(&keyed)));
        assert!(clone.call(()).await.is_err());
        assert!(!guard.validate(&request(&profile)));
        assert!(service.call(()).await.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    async fn fixture() -> (TcpListener, String) {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let base = format!("http://{}/v1", server.local_addr().unwrap());
        (server, base)
    }

    async fn incoming(io: &mut BufReader<TcpStream>, expected: &str) -> Vec<u8> {
        let mut line = String::new();
        io.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), expected);
        let mut size = 0usize;
        loop {
            line.clear();
            assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            match name.to_ascii_lowercase().as_str() {
                "authorization" | "cookie" | "x-api-key" | "proxy-authorization" => {
                    panic!("credential sent")
                }
                "content-length" => size = value.trim().parse().unwrap(),
                _ => (),
            }
        }
        assert!(size < 65536);
        let mut body = vec![0; size];
        io.read_exact(&mut body).await.unwrap();
        body
    }

    async fn listing_socket(server: &TcpListener) -> BufReader<TcpStream> {
        let mut io = BufReader::new(timeout(SHORT, server.accept()).await.unwrap().unwrap().0);
        assert!(incoming(&mut io, "GET /v1/models HTTP/1.1")
            .await
            .is_empty());
        io
    }

    async fn chunked(io: &mut BufReader<TcpStream>, data: &str, kind: &str) {
        let wire = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{data}\r\n",data.len());
        io.get_mut().write_all(wire.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        io.get_mut().write_all(b"0\r\n\r\n").await.unwrap();
    }

    async fn turn(
        client: &ChatClient,
        request: PreparedChatRequest,
    ) -> Result<String, ResponseError> {
        let (sender, _events) = tokio::sync::mpsc::channel(16);
        client
            .stream(request, sender, std::future::pending())
            .await
            .map(|turn| turn.text)
    }

    #[tokio::test]
    async fn listing_and_two_turns_share_one_connection_through_chunk_terminators() {
        let (server, base) = fixture().await;
        let serve = async {
            let mut io = listing_socket(&server).await;
            chunked(&mut io, DATA, "application/json").await;
            for _ in 0..2 {
                let bytes = incoming(&mut io, "POST /v1/chat/completions HTTP/1.1").await;
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["model"], MODEL);
                assert!(body.get("reasoning_budget").is_none());
                chunked(&mut io, SSE, "text/event-stream").await;
            }
        };
        let use_client = async {
            let attached = LocalAttachment::connect(&base, MODEL, "vllm")
                .await
                .unwrap();
            assert_eq!(attached.profile().adapter(), "vllm.openai_chat_completions");
            for _ in 0..2 {
                assert_eq!(
                    turn(attached.client(), request(attached.profile()))
                        .await
                        .unwrap(),
                    "reply"
                );
            }
        };
        timeout(SHORT, async { tokio::join!(serve, use_client) })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_replacement_listener_cannot_receive_the_first_turn() {
        let (server, base) = fixture().await;
        let serve = async {
            let mut io = listing_socket(&server).await;
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{DATA}",
                DATA.len()
            );
            io.get_mut().write_all(wire.as_bytes()).await.unwrap();
        };
        let ((), attached) = tokio::join!(serve, LocalAttachment::connect(&base, MODEL, "sglang"));
        let attached = attached.unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        let result = timeout(SHORT, turn(attached.client(), request(attached.profile())))
            .await
            .unwrap();
        assert!(result.is_err());
        assert!(!attached.live());
        assert!(timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn revocation_interrupts_an_active_turn_and_blocks_a_retained_client() {
        let (server, base) = fixture().await;
        let serve = async {
            let mut io = listing_socket(&server).await;
            chunked(&mut io, DATA, "application/json").await;
            io
        };
        let (mut io, attached) = tokio::join!(
            serve,
            LocalAttachment::connect(&base, MODEL, "openai_compatible")
        );
        let attached = attached.unwrap();
        let client = attached.client().clone();
        let stop = async {
            incoming(&mut io, "POST /v1/chat/completions HTTP/1.1").await;
            attached.revoke();
            attached.revoked().await;
        };
        let ((), result) = timeout(SHORT, async {
            tokio::join!(stop, turn(&client, request(attached.profile())))
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert!(!attached.live());
        let prepared = request(attached.profile());
        drop(attached);
        assert!(timeout(SHORT, turn(&client, prepared))
            .await
            .unwrap()
            .is_err());
    }

    #[tokio::test]
    async fn only_complete_reusable_http11_listings_are_admitted() {
        let size = DATA.len();
        for head in [
            format!("HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: {size}"),
            format!("HTTP/1.1 200 OK\r\nConnection: Close\r\nContent-Length: {size}"),
            format!("HTTP/1.1 200 OK\r\nConnection: keep-alive, close\r\nContent-Length: {size}"),
            format!("HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: {size}"),
            format!("HTTP/1.1 201 Created\r\nContent-Length: {size}"),
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}", size + 1),
            "HTTP/1.1 200 OK\r\nContent-Length: 1048577".into(),
            "HTTP/1.1 200 OK".into(),
        ] {
            let (server, base) = fixture().await;
            let serve = async {
                let mut io = listing_socket(&server).await;
                let wire = format!("{head}\r\n\r\n{DATA}");
                io.get_mut().write_all(wire.as_bytes()).await.unwrap();
            };
            let ((), result) = tokio::join!(serve, LocalAttachment::connect(&base, MODEL, "mlx"));
            assert_eq!(result.err().unwrap().to_string(), UNAVAILABLE);
        }
    }
}
