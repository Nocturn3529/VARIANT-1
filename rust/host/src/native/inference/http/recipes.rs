use super::{failure, unavailable, Native};
use axum::{
    body::{to_bytes, Body},
    extract::{FromRequestParts, Path, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use serde_json::{json, Number};
use std::{sync::Arc, time::Duration};

fn supplied<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    #[serde(default, deserialize_with = "supplied")]
    request_id: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    expected_updated_at: Option<Number>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evict {
    #[serde(default, deserialize_with = "supplied")]
    id: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    expected_instance: Option<String>,
}

fn invalid() -> Response {
    failure(StatusCode::BAD_REQUEST, "Invalid recipe control request")
}

fn conflict() -> Response {
    failure(StatusCode::CONFLICT, "Local runtime operation unavailable")
}

fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= 120
        && id.trim() == id
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control)
}

async fn control<T: Default + DeserializeOwned>(body: Body) -> Result<T, Response> {
    let bytes = tokio::time::timeout(Duration::from_secs(5), to_bytes(body, 4096))
        .await
        .map_err(|_| failure(StatusCode::REQUEST_TIMEOUT, "Control request timed out"))?
        .map_err(|_| failure(StatusCode::PAYLOAD_TOO_LARGE, "Control body exceeds 4 KiB"))?;
    if bytes.is_empty() {
        return Ok(T::default());
    }
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(invalid());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

impl Native {
    pub(super) async fn http_launch(self: &Arc<Self>, request: Request) -> Response {
        let (mut parts, body) = request.into_parts();
        let Ok(Path(id)) = Path::<String>::from_request_parts(&mut parts, &()).await else {
            return invalid();
        };
        if parts.uri.query().is_some() || !valid_id(&id) {
            return invalid();
        }
        let options = match control::<Launch>(body).await {
            Ok(options) => options,
            Err(reply) => return reply,
        };
        let request_id = match options.request_id {
            Some(key)
                if !key.is_empty()
                    && key.len() <= 200
                    && key.trim() == key
                    && !key.chars().any(char::is_control) =>
            {
                key
            }
            Some(_) => return invalid(),
            None => match crate::secret() {
                Ok(key) => key,
                Err(_) => return unavailable(),
            },
        };
        let mut msg = json!({"type":"inference:recipe:launch","id":id,"request_id":request_id});
        if let Some(time) = options.expected_updated_at {
            msg["expected_updated_at"] = time.into();
        }
        match self.change_process(&msg).await {
            Ok(mut receipt) => {
                receipt["request_id"] = request_id.into();
                Json(receipt).into_response()
            }
            Err(_) => conflict(),
        }
    }

    pub(super) async fn http_evict(&self, request: Request) -> Response {
        if request.uri().query().is_some() {
            return invalid();
        }
        let Ok(target) = self.catalog.local.eviction_target() else {
            return conflict();
        };
        let options = match control::<Evict>(request.into_body()).await {
            Ok(options) => options,
            Err(reply) => return reply,
        };
        if options.id.as_deref().is_some_and(|id| !valid_id(id))
            || options.expected_instance.as_ref().is_some_and(|value| {
                value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return invalid();
        }
        match self
            .evict_process(
                target,
                options.id.as_deref(),
                options.expected_instance.as_deref(),
            )
            .await
        {
            Ok(()) => Json(json!({"ok":true})).into_response(),
            Err(_) => conflict(),
        }
    }
}
