use super::{catalog::SAVE_FAILED, field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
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
        let default = self.catalog.new_chat_route();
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

    pub(super) async fn model_configuration(&self) -> Result<Value> {
        let mut status = config(&self.catalog.default_route());
        status["local"] = self.catalog.local.status();
        status["voice"] = self.speech.state().await?;
        Ok(status)
    }

    pub(super) async fn read_settings(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let request = field(msg, "request_id");
        if kind == "config:get" {
            let mut status = self.model_configuration().await?;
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
        let catalog = self.catalog.snapshot();
        let model = catalog.resolve(&current);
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
            "model:options" => {
                let (default, source) = catalog.new_chat();
                json!({"type":"model:options","schema":"variant1.model-options.v1",
                "session_id":id,"request_id":request,"current":current,"default":default,
                "default_source":source,"local_model":self.catalog.local.default_model(),"providers":catalog.providers_for(&current)})
            }
            _ => {
                let used = self
                    .usage
                    .lock()
                    .unwrap()
                    .get(id)
                    .filter(|(p, m, _)| current["provider"] == *p && current["model"] == *m)
                    .map(|(_, _, n)| *n);
                let (limit, configured) = if current["mode"] == "local" {
                    catalog
                        .local_status(&current)
                        .map(|status| (status["effective_context"].clone(), true))
                        .unwrap_or((Value::Null, false))
                } else {
                    (json!(model.and_then(|m| m.limit)), model.is_some())
                };
                json!({"type":"chat:context","session_id":id,"request_id":request,
                    "used_tokens":used,"context_limit_tokens":limit,"model_configured":configured})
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

    async fn apply_session_model(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        guard: Admission,
    ) -> Result<Value> {
        let id = field(msg, "id").to_owned();
        let sid = id.clone();
        self.db(move |s| {
            s.head(&sid)?;
            ensure!(!s.is_gateway(&sid)?, "gateway settings are pinned");
            Ok(())
        })
        .await?;
        if msg["mode"] == "local" {
            let host = self.clone();
            let request = msg.clone();
            let target =
                tokio::task::spawn_blocking(move || host.catalog.requested_local(&request))
                    .await?
                    .context("missing local model")?;
            if self.catalog.normalized_route(msg).is_none() {
                ensure!(
                    peer.pinned.is_none(),
                    "select a local model from the main window"
                );
                self.catalog
                    .select_local(field(&target, "path"), field(&target, "mmproj"))
                    .await?;
            }
        }
        let route = self
            .catalog
            .normalized_route(msg)
            .context("model unavailable")?;
        let save = route.clone();
        self.db(move |s| {
            let _guard = guard;
            s.set_model_route(&id, &save)
        })
        .await?;
        Ok(route)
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
        if !request.is_empty()
            && request.chars().count() <= 512
            && ["session_id", "chat_id"]
                .iter()
                .all(|key| msg.get(key).is_none_or(|v| v == "" || v == id))
        {
            if let Ok(guard) = Admission::reserve(self, id, peer, "") {
                if let Ok(route) = self.apply_session_model(peer, msg, guard).await {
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
