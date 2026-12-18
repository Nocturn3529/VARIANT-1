use super::{field, inventory, now, runtime, Native};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Request,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::stream;
use reqwest::{Client, Response as Reply};
use serde_json::{json, Value};
use std::{io, path::Path, sync::Arc, time::Duration};
use tokio::sync::{watch, Semaphore};
use variant1_host::models::{ChatStream, LocalLease};

pub(in crate::native) mod history;
mod recipes;
use history::Receipt;

const MAX_BODY: usize = 64 * 1024 * 1024;

pub(super) struct Gateway {
    slots: Arc<Semaphore>,
}

impl Gateway {
    pub(super) fn stop(&self) {
        self.slots.close();
    }

    pub(super) fn open() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(2)),
        }
    }
}

fn failure(code: StatusCode, reason: &'static str) -> Response {
    (code, Json(json!({"detail":reason}))).into_response()
}

fn unavailable() -> Response {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "Local inference engine unavailable",
    )
}

fn upstream_error() -> Response {
    failure(StatusCode::BAD_GATEWAY, "Local inference request failed")
}

fn name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("variant1-local")
}

async fn payload(body: Body) -> Result<Value, Response> {
    let data = tokio::time::timeout(Duration::from_secs(30), to_bytes(body, MAX_BODY))
        .await
        .map_err(|_| failure(StatusCode::REQUEST_TIMEOUT, "Request body timeout"))?
        .map_err(|_| {
            failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Inference request exceeds 64 MiB",
            )
        })?;
    tokio::task::spawn_blocking(move || {
        serde_json::from_slice::<Value>(&data)
            .ok()
            .filter(Value::is_object)
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Valid JSON object required"))
}

async fn buffered(mut response: Reply) -> anyhow::Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(chunk.len() <= MAX_BODY - data.len(), "oversize local reply");
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn client(lease: &LocalLease, tokenize: bool) -> reqwest::Result<Client> {
    if let Some(verified) = lease.borrowed_transport() {
        return Ok(verified.clone());
    }
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(if tokenize { 30 } else { 600 }))
        .build()
}

struct Streaming {
    reply: Reply,
    _lease: LocalLease,
    _capacity: tokio::sync::OwnedSemaphorePermit,
    stopping: watch::Receiver<bool>,
    receipt: Receipt,
    decoder: ChatStream,
}

impl Streaming {
    async fn next(mut self) -> io::Result<Option<(Bytes, Self)>> {
        let chunk = tokio::select! {
            biased;
            _=self.stopping.wait_for(|stop|*stop)=>return Err(io::Error::new(io::ErrorKind::Interrupted,"Host stopping")),
            chunk=self.reply.chunk()=>chunk
        };
        match chunk {
            Ok(Some(bytes)) => {
                if self
                    .decoder
                    .feed(&bytes, |event| self.receipt.event(event))
                    .is_ok()
                {
                    return Ok(Some((bytes, self)));
                }
            }
            Ok(None) => {
                if self
                    .decoder
                    .finish(|event| self.receipt.event(event))
                    .is_ok()
                {
                    self.receipt.finish("complete").await;
                    return Ok(None);
                }
            }
            Err(_) => {}
        }
        self.receipt.finish("error").await;
        Err(io::Error::other("Incomplete local inference stream"))
    }
}

impl Native {
    pub(crate) async fn inference_http(self: &Arc<Self>, request: Request) -> Response {
        tokio::select! {
            biased;
            _=self.wait_for_stop()=>unavailable(),
            response=self.inference_route(request)=>response,
        }
    }

    async fn inference_route(self: &Arc<Self>, request: Request) -> Response {
        let local = &self.catalog.local;
        let path = request.uri().path();
        match path {
            "/status" | "/v1/status" => {
                let mut page = json!({"type":"inference:operations"});
                if self.project_launches(&mut page).await.is_err() {
                    return unavailable();
                }
                let engine = local.status();
                return Json(
                    json!({"ready":engine["ready"]==true,"model":name(field(&engine,"model")),
                    "runtime":engine,"recipes":page["runtime"]}),
                )
                .into_response();
            }
            "/gpus" => {
                return match self.hardware_telemetry().await {
                    Ok(mut sample) => Json(sample["gpus"].take()).into_response(),
                    Err(_) => failure(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Hardware sample unavailable",
                    ),
                };
            }
            "/evict" => return self.http_evict(request).await,
            _ if path.starts_with("/launch/") => return self.http_launch(request).await,
            "/runtime/targets" | "/recipes" => {
                let Ok(permit) = self.inference.slots.clone().try_acquire_owned() else {
                    return failure(StatusCode::TOO_MANY_REQUESTS, "Inventory busy");
                };
                let targets = path == "/runtime/targets";
                let root = self.inference.profile.clone();
                let engine = local.status();
                return match tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
                    let _permit = permit;
                    let root = root.canonicalize()?;
                    if targets {
                        Ok(json!({"items":runtime::targets(&runtime::status(&root,&engine)?)}))
                    } else {
                        inventory::recipes(&root)
                    }
                })
                .await
                {
                    Ok(Ok(mut value)) => {
                        if !targets && self.project_launches(&mut value).await.is_err() {
                            return unavailable();
                        }
                        Json(value).into_response()
                    }
                    _ => failure(StatusCode::INTERNAL_SERVER_ERROR, "Inventory unavailable"),
                };
            }
            "/v1/models" | "/v1/chat/completions" | "/v1/tokenize" | "/tokenize" => {}
            _ => return failure(StatusCode::NOT_FOUND, "Unknown inference endpoint"),
        }
        let gateway = &self.inference.gateway;
        let Ok(capacity) = gateway.slots.clone().try_acquire_owned() else {
            return failure(StatusCode::TOO_MANY_REQUESTS, "Local inference busy");
        };
        let listing = path == "/v1/models";
        let tokenize = matches!(path, "/v1/tokenize" | "/tokenize");
        let mut body = if listing {
            Value::Null
        } else {
            match payload(request.into_body()).await {
                Ok(body) => body,
                Err(response) => return response,
            }
        };
        let selected = local.current();
        if selected.is_empty() {
            return unavailable();
        }
        let model = name(&selected);
        if !listing && !tokenize {
            let requested = body["model"].as_str().unwrap_or_default().trim();
            if !(body["model"].is_null()
                || body["model"].is_string()
                    && (matches!(requested, "" | "default" | "variant1-local")
                        || requested == model))
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({"error":{"type":"invalid_request_error","code":"model_not_attached",
                    "message":"Requested model is not attached to the active local runtime"}}),
                    ),
                )
                    .into_response();
            }
            body["model"] = json!(model);
        }
        let Ok(lease) = local.acquire(&selected).await else {
            return unavailable();
        };
        if !lease.profile.is_loopback() {
            return unavailable();
        }
        if listing {
            return Json(json!({"object":"list","data":[{"id":model,"object":"model","created":now().unwrap_or_default() as u64,
                "owned_by":"variant1","runtime":"llamacpp"}]})).into_response();
        }
        let Ok(client) = client(&lease, tokenize) else {
            return unavailable();
        };
        let url = lease.profile.url();
        if tokenize {
            let Some(base) = url.strip_suffix("/v1/chat/completions") else {
                return unavailable();
            };
            let content = body["content"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| body["text"].as_str())
                .unwrap_or_default();
            let Ok(response) = client
                .post(format!("{base}/tokenize"))
                .timeout(Duration::from_secs(30))
                .json(&json!({"content":content}))
                .send()
                .await
            else {
                return upstream_error();
            };
            let status = response.status();
            let Ok(data) = buffered(response).await else {
                return upstream_error();
            };
            if status.is_success() {
                if let Ok(result) = serde_json::from_slice::<Value>(&data) {
                    if let Some(tokens) = result["tokens"].as_array() {
                        return Json(json!({"count":tokens.len()})).into_response();
                    }
                }
            }
            return (status, [(header::CONTENT_TYPE, "application/json")], data).into_response();
        }
        let mut receipt = self.telemetry.local.begin(model, "gateway");
        let Ok(response) = client.post(url).json(&body).send().await else {
            receipt.finish("error").await;
            return upstream_error();
        };
        let status = response.status();
        if status.is_success() && body["stream"] == true {
            let state = Streaming {
                reply: response,
                _lease: lease,
                _capacity: capacity,
                stopping: self.stopping.subscribe(),
                receipt,
                decoder: ChatStream::default(),
            };
            return (
                status,
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream::try_unfold(state, Streaming::next)),
            )
                .into_response();
        }
        let Ok(data) = buffered(response).await else {
            receipt.finish("error").await;
            return upstream_error();
        };
        if let Ok(value) = serde_json::from_slice::<Value>(&data) {
            receipt.metadata(&value)
        }
        receipt
            .finish(if status.is_success() {
                "complete"
            } else {
                "error"
            })
            .await;
        (status, [(header::CONTENT_TYPE, "application/json")], data).into_response()
    }
}
