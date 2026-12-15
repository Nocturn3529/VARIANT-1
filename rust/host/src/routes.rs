use axum::{
    body::{to_bytes, Body},
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        OriginalUri, Query, Request, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tokio_tungstenite::{
    tungstenite::{Error as WsError, Message as Frame},
    WebSocketStream,
};

use super::{Host, Runtime, RUNTIME_HEADER};

const MAX_MESSAGE: usize = 16 * 1024 * 1024;

pub fn router(host: Arc<Host>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/shutdown", post(shutdown))
        .route("/ws", get(websocket))
        .route("/_runtime/session", post(session))
        .route("/hook/{token}", post(service))
        .route("/peers/bridge", post(service))
        .route("/v1/models", get(service))
        .route("/v1/chat/completions", post(service))
        .route("/v1/tokenize", post(service))
        .route("/tokenize", post(service))
        .route("/status", get(service))
        .route("/v1/status", get(service))
        .route("/gpus", get(service))
        .route("/runtime/targets", get(service))
        .route("/recipes", get(service))
        .route("/launch/{recipe_id}", post(service))
        .route("/evict", post(service))
        .with_state(host)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    !b.is_empty() && a.ct_eq(b).into()
}

fn authorized(host: &Host, headers: &HeaderMap) -> bool {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    auth.next()
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|token| same(token, host.token.as_bytes()))
        && auth.next().is_none()
}

fn error(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({"ok":false,"error":message}))).into_response()
}

async fn health(State(host): State<Arc<Host>>) -> Response {
    let service = match &host.runtime {
        Runtime::Attached { service, .. } => service,
        Runtime::Native(native) => {
            return Json(json!({
                "status":"ok","ready":true,"version":host.version,"instance_id":host.instance,
                "host_runtime":"rust","service_runtime":"native","sessions":{"ready":true},
                "startup_error":"","startup_failures":[],"engine_ready":native.engine_ready(),
                "execution":native.execution_status(),
                "work":native.work_status(),"coding":native.coding_status()
            }))
            .into_response();
        }
    };
    match service.health().await {
        Ok(mut report)
            if report["instance_id"] == host.instance && report["version"] == host.version =>
        {
            report["host_runtime"] = "rust".into();
            report["service_runtime"] = "adapter".into();
            Json(report).into_response()
        }
        _ => error(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
    }
}

async fn shutdown(State(host): State<Arc<Host>>, headers: HeaderMap) -> Response {
    if !authorized(&host, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let pending = matches!(&host.runtime, Runtime::Native(native) if native.may_drain_kernels());
    host.begin_shutdown();
    let mut response = (StatusCode::ACCEPTED, Json(json!({"ok":true}))).into_response();
    if pending {
        response.headers_mut().insert(
            "x-variant1-kernel-drain",
            header::HeaderValue::from_static("pending"),
        );
    }
    response
}

async fn session(State(host): State<Arc<Host>>, request: Request) -> Response {
    let Runtime::Attached { service, sessions } = &host.runtime else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut keys = request.headers().get_all(RUNTIME_HEADER).iter();
    if !keys
        .next()
        .is_some_and(|key| same(key.as_bytes(), service.key.as_bytes()))
        || keys.next().is_some()
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(bytes) = to_bytes(request.into_body(), MAX_MESSAGE + 4096).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    #[derive(Deserialize)]
    struct SessionRequest {
        message: Value,
        pinned_chat_id: Option<String>,
        work_chat_id: Option<String>,
        work_state: Option<Value>,
    }
    let Ok(input) = serde_json::from_slice::<SessionRequest>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let reply = if let Some(chat) = input.work_chat_id {
        host.work
            .handle(
                &input.message,
                &chat,
                Some(input.work_state.as_ref().unwrap_or(&Value::Null)),
            )
            .await
    } else {
        sessions
            .handle(&input.message, input.pinned_chat_id.as_deref())
            .await
    };
    match reply {
        Some(reply) => Json(reply).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn webhook(native: &super::Native, token: &str, request: Request) -> Response {
    use variant1_host::workspace::Webhook;
    let headers = request.headers();
    let key = headers
        .get("idempotency-key")
        .or_else(|| headers.get("x-request-id"));
    let key = match key.map(|v| v.to_str()).transpose() {
        Ok(value) => value.unwrap_or_default().trim().chars().take(200).collect(),
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid request key"),
    };
    let body = match timeout(
        Duration::from_secs(5),
        to_bytes(request.into_body(), 1024 * 1024),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "payload too large"),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request timeout"),
    };
    let payload = String::from_utf8_lossy(&body[..body.len().min(8000)]).into_owned();
    match native
        .automations
        .webhook(token.to_owned(), key, payload)
        .await
    {
        Ok(Webhook::Accepted(reply)) => (StatusCode::ACCEPTED, Json(reply)).into_response(),
        Ok(Webhook::Missing) => error(StatusCode::NOT_FOUND, "no matching enabled webhook"),
        Ok(Webhook::Conflict) => error(
            StatusCode::CONFLICT,
            "request key was already used for a different payload",
        ),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook admission could not be confirmed",
        ),
    }
}

async fn service(State(host): State<Arc<Host>>, request: Request) -> Response {
    if let Runtime::Native(native) = &host.runtime {
        if let Some(token) = request
            .uri()
            .path()
            .strip_prefix("/hook/")
            .map(str::to_owned)
        {
            return webhook(native, &token, request).await;
        }
    }
    if request.uri().path() == "/peers/bridge" {
        if let Runtime::Native(native) = &host.runtime {
            let Some(bridge) = &host.peer_bridge else {
                return error(StatusCode::NOT_FOUND, "peer bridge disabled");
            };
            return bridge.handle(request, native.busy_chats()).await;
        }
    }
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    if path != "/peers/bridge" && !path.starts_with("/hook/") && !authorized(&host, &parts.headers)
    {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let service = match &host.runtime {
        Runtime::Native(native) => {
            return native
                .inference_http(Request::from_parts(parts, body))
                .await
        }
        Runtime::Attached { service, .. } => service,
    };
    if path.split('/').any(|part| {
        matches!(
            part.to_ascii_lowercase().replace("%2e", ".").as_str(),
            "." | ".."
        )
    }) || path.contains('\\')
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let target = parts.uri.path_and_query().unwrap().as_str();
    let Ok(mut upstream) = service.request(parts.method, target) else {
        return error(StatusCode::BAD_GATEWAY, "service unavailable");
    };
    for name in [
        "authorization",
        "content-type",
        "idempotency-key",
        "x-request-id",
        "accept",
    ] {
        if let Some(value) = parts.headers.get(name) {
            upstream = upstream.header(name, value);
        }
    }
    let Ok(reply) = upstream
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
    else {
        return error(StatusCode::BAD_GATEWAY, "service unavailable");
    };
    let status = reply.status();
    let headers = reply.headers().clone();
    let mut output = Response::new(Body::from_stream(reply.bytes_stream()));
    *output.status_mut() = status;
    for (name, value) in &headers {
        if !matches!(
            name.as_str(),
            "connection" | "transfer-encoding" | "keep-alive" | "upgrade"
        ) {
            output.headers_mut().append(name, value.clone());
        }
    }
    output
}

#[derive(Deserialize)]
struct Credentials {
    token: String,
    #[serde(default)]
    view_role: String,
    #[serde(default)]
    view_chat_id: String,
    #[serde(default)]
    view_handoff: Option<String>,
}

async fn websocket(
    State(host): State<Arc<Host>>,
    OriginalUri(uri): OriginalUri,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Ok(Query(query)) = Query::<Credentials>::try_from_uri(&uri) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let role = query.view_role.trim().to_ascii_lowercase();
    let handoff = query.view_handoff.is_some();
    if !same(query.token.as_bytes(), host.token.as_bytes())
        || !matches!(role.as_str(), "" | "main" | "detached_chat")
        || (role == "detached_chat" && query.view_chat_id.trim().is_empty())
        || handoff
            && (query.view_role != "detached_chat"
                || query.view_handoff.as_deref() != Some("1")
                || query.view_chat_id.trim() != query.view_chat_id)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let service = match &host.runtime {
        Runtime::Attached { .. } if handoff => return StatusCode::FORBIDDEN.into_response(),
        Runtime::Attached { service, .. } => service,
        Runtime::Native(native) => {
            let native = native.clone();
            let pinned = (role == "detached_chat").then(|| query.view_chat_id.trim().to_owned());
            if let Some(id) = &pinned {
                if !native.has_session(id).await {
                    return StatusCode::FORBIDDEN.into_response();
                }
            }
            return upgrade
                .max_message_size(MAX_MESSAGE)
                .on_upgrade(move |client| native.connect(client, host, pinned, handoff));
        }
    };
    let target = uri.path_and_query().unwrap().as_str();
    let upstream = match timeout(Duration::from_secs(8), service.connect(target)).await {
        Ok(Ok(upstream)) => upstream,
        Ok(Err(WsError::Http(res))) if res.status() == StatusCode::FORBIDDEN => {
            return StatusCode::FORBIDDEN.into_response();
        }
        _ => return StatusCode::BAD_GATEWAY.into_response(),
    };
    let mut stop = host.shutdown.subscribe();
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |client| async move {
            tokio::select! {
                _ = stop.wait_for(|value| *value) => {},
                _ = forward(client, upstream) => {},
            }
        })
}

async fn forward<S: AsyncRead + AsyncWrite + Unpin>(
    client: WebSocket,
    service: WebSocketStream<S>,
) {
    let (mut desktop_out, mut desktop_in) = client.split();
    let (mut service_out, mut service_in) = service.split();
    let requests = async {
        while let Some(Ok(message)) = desktop_in.next().await {
            let next = match message {
                Message::Text(text) => Frame::text(text.as_str()),
                Message::Binary(_) | Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
            };
            if service_out.send(next).await.is_err() {
                break;
            }
        }
        let _ = service_out.close().await;
    };
    let replies = async {
        while let Some(Ok(frame)) = service_in.next().await {
            let next = match frame {
                Frame::Text(text) => Message::text(text.as_str()),
                Frame::Binary(data) => Message::Binary(data),
                Frame::Close(_) => break,
                _ => continue,
            };
            if desktop_out.send(next).await.is_err() {
                break;
            }
        }
        let _ = desktop_out.close().await;
    };
    tokio::select! { _ = requests => {}, _ = replies => {} }
}
