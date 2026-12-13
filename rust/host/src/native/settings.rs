use super::{catalog::SAVE_FAILED, field, send, Admission, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;

fn config(route: &Value) -> Value {
    json!({"type":"config","mode":route["mode"],"provider":route["provider"],
        "cloud_model":route["model"],"model_ready":!route.is_null()})
}

impl Native {
    pub(super) async fn navigate(&self, peer: &mut Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let id = field(msg, "id");
        let request = field(msg, "request_id");
        let pinned = peer.pinned.as_deref();
        let out = &peer.out;

        let new = kind == "chat:session:new";
        let key = request.to_string();
        let selected = id.to_owned();
        let default = self.catalog.default_route();
        let detached = pinned.is_some();
        let result = self
            .db(move |s| {
                if detached {
                    return s.head(&selected);
                }
                if !new {
                    return s.select(&selected);
                }
                s.create_with_default("", &key, &default)
            })
            .await;
        let Ok(next) = result else {
            return send(
                out,
                json!({"type":if new {"chat:new:result"}else{"chat:switch:result"},
                        "status":"rejected","error":"session_unavailable","request_id":request}),
            )
            .await;
        };
        self.list(peer).await?;
        self.session(peer, &next.session_id, Some(request)).await
    }

    pub(super) async fn read_settings(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let request = field(msg, "request_id");
        if kind == "config:get" {
            let mut status = config(&self.catalog.default_route());
            if !request.is_empty() {
                status["request_id"] = request.into();
            }
            return send(&peer.out, status).await;
        }
        let id = [field(msg, "session_id"), field(msg, "id"), &peer.viewed]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let target = id.to_owned();
        let selected = self.db(move |s| s.model_route(&target)).await;
        let current =
            match selected {
                Ok(route) => route.unwrap_or(Value::Null),
                Err(_) if kind == "session:settings:get" => return send(
                    &peer.out,
                    json!({"type":"session:settings:snapshot","session_id":id,"request_id":request,
                "pending":false,"route":null,"error":"unknown_session"}),
                )
                .await,
                Err(error) => return Err(error),
            };
        let model = self.catalog.resolve(&current);
        let response = match kind {
            "session:settings:get" => {
                let pending = self
                    .active
                    .lock()
                    .unwrap()
                    .get(id)
                    .is_some_and(|r| r.ticket.is_empty());
                json!({"type":"session:settings:snapshot","session_id":id,"request_id":request,"pending":pending,"route":current})
            }
            "model:options" => json!({"type":"model:options","schema":"variant1.model-options.v1",
                "session_id":id,"request_id":request,"current":current,"default":self.catalog.default_route(),
                "default_source":"configured","local_model":"","providers":self.catalog.providers_for(&current)}),
            _ => {
                let used = self
                    .usage
                    .lock()
                    .unwrap()
                    .get(id)
                    .filter(|(p, m, _)| current["provider"] == *p && current["model"] == *m)
                    .map(|(_, _, n)| *n);
                json!({"type":"chat:context","session_id":id,"request_id":request,
                    "used_tokens":used,"context_limit_tokens":model.and_then(|m|m.limit),"model_configured":model.is_some()})
            }
        };
        send(&peer.out, response).await
    }

    async fn change_default(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let out = &peer.out;
        let result = if peer.pinned.is_some() {
            Err((
                "main_deck_required",
                "Change the default model in the main window.",
            ))
        } else {
            let owner = self.clone();
            let choice = msg.clone();
            tokio::task::spawn_blocking(move || owner.catalog.save_default(&choice))
                .await
                .unwrap_or(Err(SAVE_FAILED))
        };
        match result {
            Ok(route) => {
                if !request.is_empty() {
                    send(out, json!({"type":"mode:ack","request_id":request,"status":"applied","route":route})).await?;
                }
                send(out, config(&route)).await
            }
            Err((code, error)) => {
                let reply = if request.is_empty() {
                    json!({"type":"error","code":code,"error":error})
                } else {
                    json!({"type":"mode:ack","request_id":request,"status":"rejected","code":code,"error":error})
                };
                send(out, reply).await
            }
        }
    }

    pub(super) async fn change_model(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        if !field(msg, "scope").eq_ignore_ascii_case("session") {
            return self.change_default(peer, msg).await;
        }
        let request = field(msg, "request_id");
        let id = field(msg, "id");
        let out = &peer.out;
        let mut ack = json!({"type":"session:settings:ack","request_id":request,"session_id":id,
                    "operation":"mode:set","status":"rejected","error":"model_unavailable"});
        if let Some(route) = self.catalog.normalized_route(msg).filter(|_| {
            !request.is_empty()
                && request.chars().count() <= 512
                && (field(msg, "session_id").is_empty() || field(msg, "session_id") == id)
        }) {
            if let Ok(guard) = Admission::reserve(self, id, peer, "") {
                let save = route.clone();
                let target = id.to_owned();
                let result = self
                    .db(move |s| {
                        let _guard = guard;
                        s.set_model_route(&target, &save)
                    })
                    .await;
                if result.is_ok() {
                    self.usage.lock().unwrap().remove(id);
                    ack["status"] = "applied".into();
                    ack["route"] = route;
                    ack.as_object_mut().unwrap().remove("error");
                }
            } else {
                ack["error"] = "session_busy".into()
            }
        }
        send(out, ack).await
    }
}
