use super::{ChatProfile, Endpoint, ResponseError, AUTHORIZATION, CONTENT_TYPE};
use crate::credentials::subscription::google;
use crate::models::messages::PendingReplay;
use axum::body::Bytes;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const INVALID: ResponseError = ResponseError::Configuration;

pub(super) struct GoogleRequest {
    body: Bytes,
    digest: [u8; 32],
}

impl GoogleRequest {
    pub(super) fn into_body(self) -> Result<Bytes, ResponseError> {
        if <[u8; 32]>::from(Sha256::digest(&self.body)) != self.digest {
            return Err(INVALID);
        }
        Ok(self.body)
    }
}

impl ChatProfile {
    pub(in crate::models) fn google_scope(&self) -> Option<Value> {
        let grant = self.grant.as_ref()?;
        if self.builtin != Some(google::PROVIDER)
            || self.endpoint() != Endpoint::Gemini
            || self.url != google::STREAM
            || self.base_url != google::BASE
            || self.headers.len() != 3
            || self.headers.get("user-agent")? != google::AGENT
            || self.headers.get(CONTENT_TYPE)? != "application/json"
            || !self.headers.get(AUTHORIZATION)?.is_sensitive()
            || self
                .headers
                .get(AUTHORIZATION)?
                .to_str()
                .ok()?
                .strip_prefix("Bearer ")?
                .is_empty()
            || !google::model(self.model())
            || self.google_project.as_deref()?.is_empty()
            || grant.principal.as_deref()?.is_empty()
            || !grant.current()
            || grant.pending()
        {
            return None;
        }
        Some(json!([
            self.projection_route(google::PROVIDER, ""),
            self.google_chat.as_deref()?
        ]))
    }

    pub(super) fn google_request(
        &self,
        messages: &[Value],
        plain: &Value,
        continuation: Option<&PendingReplay>,
    ) -> Result<Option<GoogleRequest>, ResponseError> {
        if self.builtin != Some(google::PROVIDER) {
            return Ok(None);
        }
        self.google_scope().ok_or(INVALID)?;
        if messages.iter().any(|message| {
            message["tool_calls"].as_array().is_some_and(|calls| {
                calls
                    .iter()
                    .any(|call| call.get("provider_replay").is_some())
            })
        }) {
            return Err(ResponseError::InvalidMessages);
        }
        let mut request = plain.clone();
        if let Some(prior) = continuation {
            prior.apply(&mut request)?;
        } else if request.get("tools").is_some() {
            return Err(INVALID);
        }
        let project = self.google_project.as_deref().ok_or(INVALID)?.as_str();
        let chat = self.google_chat.as_deref().ok_or(INVALID)?;
        let mut hash = Sha256::new();
        hash.update(project.as_bytes());
        hash.update(b":variant1-pc-v1-");
        hash.update(chat.get(..40).ok_or(INVALID)?.as_bytes());
        let digest = hash.finalize();
        let session = i64::from_be_bytes(digest[..8].try_into().map_err(|_| INVALID)?);
        request["sessionId"] = session.to_string().into();
        if request.get("tools").is_some() {
            request["toolConfig"] = json!({"functionCallingConfig":{"mode":"VALIDATED"}});
        }
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| INVALID)?;
        nonce[6] = (nonce[6] & 15) | 64;
        nonce[8] = (nonce[8] & 63) | 128;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| INVALID)?
            .as_millis();
        let id = format!(
            "agent/{}/{millis}/{:032x}/0",
            &format!("{digest:x}")[..12],
            u128::from_be_bytes(nonce)
        );
        let envelope = json!({"model":self.model(),"project":project,"request":request,"requestId":id,"userAgent":"antigravity","requestType":"agent"});
        let bytes = Zeroizing::new(serde_json::to_vec(&envelope).map_err(|_| INVALID)?);
        Ok(Some(GoogleRequest {
            digest: Sha256::digest(bytes.as_slice()).into(),
            body: Bytes::from_owner(bytes),
        }))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{ChatOptions, PreparedChatRequest};
    use super::*;
    use crate::credentials::subscription::google::tests::{
        Fixture, ACCESS, MODEL, PROJECT, SECRET,
    };
    use crate::models::{response, ModelAccess, ResponsesReplay};
    use std::future::pending;
    use tokio::sync::{mpsc, watch};

    fn route() -> Value {
        json!({"mode":"cloud","provider":google::PROVIDER,"model":MODEL})
    }

    fn profile(f: &Fixture, access: &ModelAccess, chat: &str) -> ChatProfile {
        let selected = access
            .catalog(&f.config)
            .unwrap()
            .profile_for(&route())
            .unwrap();
        access
            .authenticate(&f.config, &route(), selected, chat)
            .unwrap()
            .with_source_checks(&f.config, Some(&f.key), None, None, Some(&f.source))
            .unwrap()
    }

    fn body(request: &PreparedChatRequest) -> Value {
        serde_json::from_slice(&request.destination.google.as_ref().unwrap().body).unwrap()
    }

    #[test]
    fn google_envelope_is_immutable_private_and_bound_to_one_application_lease() {
        let f = Fixture::new();
        let denied = ModelAccess::open(&f.config, &f.key).unwrap();
        assert!(denied
            .catalog(&f.config)
            .unwrap()
            .profile_for(&route())
            .is_none());
        assert!(denied
            .subscription_discovery(&f.config, google::PROVIDER)
            .is_err());
        let access = ModelAccess::with_google(&f.config, &f.key, Some(&f.source))
            .unwrap()
            .inspect_fixture();
        let client = access.client().unwrap();
        assert!(access
            .subscription_discovery(&f.config, google::PROVIDER)
            .is_ok());
        assert!(access.catalog(&f.config).unwrap().default.is_null());
        let input = [json!({"role":"user","content":"hello"})];
        let options = ChatOptions::default();
        let make = |chat: &str| {
            profile(&f, &access, chat)
                .prepare(&input, &options)
                .unwrap()
        };
        let request = make("A");
        let first = body(&request);
        let repeated = body(&make("A"));
        assert_eq!(request.url, google::STREAM);
        assert_eq!(request.headers.len(), 3);
        assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
        assert!(request.headers["authorization"].is_sensitive());
        assert_eq!(first["project"], PROJECT);
        assert_eq!(first["model"], MODEL);
        assert_eq!(first["requestType"], "agent");
        assert_eq!(first["userAgent"], "antigravity");
        assert_eq!(first["request"]["contents"], request.payload["contents"]);
        assert!(first["request"].get("toolConfig").is_none());
        assert!(first["request"]["sessionId"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .is_ok());
        assert_eq!(
            first["request"]["sessionId"],
            repeated["request"]["sessionId"]
        );
        assert_ne!(first["requestId"], repeated["requestId"]);
        assert_ne!(
            first["request"]["sessionId"],
            body(&make("B"))["request"]["sessionId"]
        );
        assert!(!request.payload.to_string().contains(PROJECT));
        assert!(request.validated_url(client.identity.as_ref()).is_ok());
        assert!(request.validated_url(client.identity.as_ref()).is_err());
        let mut redirected = make("A");
        redirected.url = google::LIST.into();
        assert!(redirected.validated_url(client.identity.as_ref()).is_err());
        let mut edited = make("A");
        edited.payload["contents"] = json!([]);
        assert!(edited.validated_url(client.identity.as_ref()).is_err());
        let mut altered = make("A").destination.google.unwrap();
        altered.body = Bytes::from_static(b"{}");
        assert!(altered.into_body().is_err());
        let profile = profile(&f, &access, "A");
        for secret in [SECRET, ACCESS, PROJECT] {
            let private = [json!({"role":"user","content":format!("sensitive {secret}")})];
            let redacted = profile.prepare(&private, &options).unwrap();
            let wire = body(&redacted);
            assert_eq!(
                wire["request"]["contents"][0]["parts"][0]["text"],
                "sensitive {{VARIANT1_SECRET:oauth}}"
            );
            assert!(!wire["request"].to_string().contains(secret));
        }
        assert!(matches!(profile.prepare(&[json!({"role":"user","content":"authorization: bearer synthetic-private-material"})],&options),Err(ResponseError::SecretEgress)));
        let stale = make("A");
        std::fs::write(&f.file, "changed").unwrap();
        assert!(stale.validated_url(client.identity.as_ref()).is_err());
        assert!(profile.prepare(&input, &options).is_err());
        assert!(access
            .subscription_discovery(&f.config, google::PROVIDER)
            .is_err());
    }

    #[test]
    fn revoked_legacy_model_and_edited_origin_invalidate_approved_google_access() {
        let f = Fixture::new();
        let access = ModelAccess::with_google(&f.config, &f.key, Some(&f.source))
            .unwrap()
            .inspect_fixture();
        let pending = access
            .catalog(&f.config)
            .unwrap()
            .profile_for(&route())
            .unwrap();
        let mut changed = f.config.clone();
        changed["cloud"]["provider_options"]["google-antigravity"]["enabled"] = false.into();
        assert!(access
            .authenticate(&changed, &route(), pending.clone(), "chat")
            .is_err());
        let mut moved = pending.clone();
        moved.url = google::LIST.to_string();
        assert!(access
            .authenticate(&f.config, &route(), moved, "chat")
            .is_err());
        let mut stale = pending;
        stale
            .headers
            .insert("x-goog-api-key", "wrong".parse().unwrap());
        assert!(access
            .authenticate(&f.config, &route(), stale, "chat")
            .is_err());
    }

    #[tokio::test]
    async fn google_tool_history_restores_private_ids_only_in_the_bound_body() {
        let f = Fixture::new();
        let access = ModelAccess::with_google(&f.config, &f.key, Some(&f.source))
            .unwrap()
            .inspect_fixture();
        let replay = ResponsesReplay::default();
        let mut history = vec![json!({"role":"user","content":"run"})];
        let options = ChatOptions {
            ipython: true,
            ..Default::default()
        };
        let first = profile(&f, &access, "chat");
        assert!(first.prepare(&history, &options).is_err());
        let mut request = first
            .prepare_with_replay(&history, &options, &replay)
            .unwrap();
        assert!(request.requests_ipython().unwrap());
        assert_eq!(
            body(&request)["request"]["toolConfig"]["functionCallingConfig"]["mode"],
            "VALIDATED"
        );
        let part = json!({"functionCall":{"name":"ipython","args":{"code":"1+1"},"id":"sensitive:raw-id"},"thoughtSignature":"private-proof"});
        let frame = json!({"response":{"candidates":[{"content":{"role":"model","parts":[part]},"finishReason":"STOP"}]}});
        let incoming: reqwest::Response =
            axum::http::Response::new(reqwest::Body::from(format!("data: {frame}\n\n"))).into();
        let (events, _rx) = mpsc::channel(16);
        let (receipt, _) = watch::channel(json!({}));
        let mut turn =
            response::read_google(incoming, Endpoint::Gemini, events, pending(), receipt)
                .await
                .unwrap();
        request
            .continuation
            .take()
            .unwrap()
            .record(&mut turn)
            .unwrap();
        history.push(turn.assistant_message());
        let call = &turn.tool_calls[0];
        assert!(call.id.starts_with("gcall_"));
        history.push(call.result_message("2"));
        let next = profile(&f, &access, "chat")
            .prepare_with_replay(&history, &options, &replay)
            .unwrap();
        let preview = next.payload.to_string();
        assert!(!preview.contains("private-proof") && !preview.contains("sensitive:raw-id"));
        let serialized = body(&next);
        let wire = &serialized["request"]["contents"];
        assert_eq!(
            wire[1]["parts"][0]["functionCall"]["id"],
            "sensitive:raw-id"
        );
        assert_eq!(wire[1]["parts"][0]["thoughtSignature"], "private-proof");
        assert_eq!(
            wire[2]["parts"][0]["functionResponse"]["id"],
            "sensitive:raw-id"
        );
        history[1]["tool_calls"][0]["provider_replay"] = json!({"gemini":{"id":"forged"}});
        assert!(profile(&f, &access, "other")
            .prepare_with_replay(&history, &options, &ResponsesReplay::default())
            .is_err());
    }
}
