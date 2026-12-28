use super::Host;
use axum::{
    body::to_bytes,
    extract::{ws::WebSocketUpgrade, OriginalUri, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::time::timeout;

const MAX_MESSAGE: usize = 16 * 1024 * 1024;

pub fn router(host: Arc<Host>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/shutdown", post(shutdown))
        .route("/ws", get(websocket))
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
    let native = &host.native;
    Json(json!({
        "status":"ok","ready":true,"version":host.version,"instance_id":host.instance,
        "host_runtime":"rust","service_runtime":"native","sessions":{"ready":true},
        "startup_error":"","startup_failures":[],"engine_ready":native.engine_ready(),
        "execution":native.execution_status(),
        "work":native.work_status(),"coding":native.coding_status()
    }))
    .into_response()
}

async fn shutdown(State(host): State<Arc<Host>>, headers: HeaderMap) -> Response {
    if !authorized(&host, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let pending = host.native.may_drain_kernels();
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

async fn webhook(native: &super::Native, token: &str, request: Request) -> Response {
    use variant1_host::workspace::Webhook;
    let headers = request.headers();
    let key = headers
        .get("idempotency-key")
        .or_else(|| headers.get("x-request-id"));
    let key = match key.map(|v| v.to_str()).transpose() {
        Ok(None) => String::new(),
        Ok(Some(value))
            if !value.trim().is_empty()
                && value.len() <= 200
                && !value.chars().any(char::is_control) =>
        {
            value.trim().to_owned()
        }
        _ => return error(StatusCode::BAD_REQUEST, "invalid request key"),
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
    if let Some(token) = request
        .uri()
        .path()
        .strip_prefix("/hook/")
        .map(str::to_owned)
    {
        return webhook(&host.native, &token, request).await;
    }
    if request.uri().path() == "/peers/bridge" {
        let Some(bridge) = &host.peer_bridge else {
            return error(StatusCode::NOT_FOUND, "peer bridge disabled");
        };
        return bridge.handle(request, host.native.busy_chats()).await;
    }
    if !authorized(&host, request.headers()) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    host.native.inference_http(request).await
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
    let native = host.native.clone();
    let pinned = (role == "detached_chat").then(|| query.view_chat_id.trim().to_owned());
    if let Some(id) = &pinned {
        if !native.has_session(id).await {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |client| native.connect(client, host, pinned, handoff))
}
