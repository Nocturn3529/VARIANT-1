use super::{catalog::Catalog, field, send, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;

fn target(msg: &Value, peer: &Peer) -> Result<Option<String>, &'static str> {
    let scope = field(msg, "scope").to_ascii_lowercase();
    if !matches!(scope.as_str(), "" | "session" | "default" | "global")
        || msg.get("scope").is_some_and(|v| !v.is_string())
    {
        return Err("invalid_scope");
    }
    let mut explicit = None;
    for key in ["id", "session_id", "chat_id"] {
        let Some(raw) = msg.get(key) else { continue };
        let id = raw.as_str().ok_or("invalid_session")?.trim();
        if id.is_empty() {
            continue;
        }
        if explicit.is_some_and(|previous| previous != id)
            || matches!(scope.as_str(), "default" | "global")
        {
            return Err("invalid_scope");
        }
        explicit = Some(id);
    }
    if let Some(owner) = peer.pinned.as_deref() {
        if explicit.is_some_and(|id| id != owner) {
            return Err("detached_chat_owner_mismatch");
        }
        return Ok(Some(owner.into()));
    }
    if scope == "session" && explicit.is_none() {
        return Ok(Some(peer.viewed.clone()));
    }
    Ok(explicit.map(str::to_owned))
}

fn snapshot(catalog: &Catalog, route: &Value) -> Value {
    let source = field(route, "mode");
    let provider = field(route, "provider");
    let mut result = json!({"type":"capabilities","model":field(route,"model"),
       "source":if source.is_empty(){"unconfigured"}else{source},
       "vision":false,"thinking":false,"ctx_size":0,"tools":false});
    match source {
        "cloud" => {
            if let (Some(selected), Some(profile)) =
                (catalog.resolve(route), catalog.provider_profile(provider))
            {
                let custom = provider.starts_with("custom-");
                result["vision"] = profile["supports_vision"]
                    .as_bool()
                    .unwrap_or(custom)
                    .into();
                result["thinking"] = profile["supports_reasoning"]
                    .as_bool()
                    .unwrap_or(custom)
                    .into();
                result["ctx_size"] = selected.limit.unwrap_or(0).into();
                result["tools"] = true.into();
            }
        }
        "local" => {
            if let Some(selected) = catalog.normalized_route(route) {
                let status = catalog.local.status();
                if selected["model"] == status["model"] {
                    result["model"] = selected["model"].clone();
                    result["tools"] = true.into();
                    result["vision"] = (!field(&status, "mmproj").is_empty()).into();
                    result["thinking"] =
                        (status["ready"] == true && status["supports_reasoning"] == true).into();
                    if status["ready"] == true || status["effective_context_source"] == "configured"
                    {
                        result["ctx_size"] =
                            status["effective_context"].as_u64().unwrap_or(0).into();
                    }
                }
            }
        }
        _ => (),
    }
    result
}

impl Native {
    pub(super) async fn capabilities(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        if msg.get("request_id").is_some_and(|v| !v.is_string()) || request.chars().count() > 512 {
            return send(
                &peer.out,
                json!({"type":"error","error":"invalid_request_id"}),
            )
            .await;
        }
        let mut reply = match target(msg, peer) {
            Err(code) => json!({"type":"error","error":code}),
            Ok(target) => {
                let host = self.clone();
                self.db(move |store| {
                    let Some(id) = target else {
                        return Ok(snapshot(&host.catalog, &host.catalog.default_route()));
                    };
                    let Ok(saved) = store.model_route(&id) else {
                        return Ok(json!({
                            "type":"error","error":"unknown_session","session_id":id
                        }));
                    };
                    let route = saved.unwrap_or(Value::Null);
                    let mut row = snapshot(&host.catalog, &route);
                    row["session_id"] = id.into();
                    row["provider"] = field(&route, "provider").into();
                    Ok(row)
                })
                .await?
            }
        };
        if !request.is_empty() {
            reply["request_id"] = request.into();
        }
        send(&peer.out, reply).await
    }
}
