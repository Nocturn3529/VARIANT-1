mod providers;

use super::{catalog::SAVE_FAILED, field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

fn config(route: &Value, prewarm: bool) -> Value {
    json!({"type":"config","mode":route["mode"].as_str().unwrap_or("local"),"provider":field(route,"provider"),
        "providers":[],"has_key":false,
        "local_engine_wanted":route["mode"]=="local" || prewarm,"local_prewarm":prewarm,"cloud_model":field(route,"model"),"model_ready":!route.is_null()})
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

    pub(super) async fn model_configuration(self: &Arc<Self>) -> Result<Value> {
        self.configuration(true).await
    }

    async fn configuration(self: &Arc<Self>, main: bool) -> Result<Value> {
        let host = self.clone();
        let mut status =
            tokio::task::spawn_blocking(move || providers::snapshot(&host.catalog, main)).await?;
        status["local"] = self.catalog.local.status();
        status["voice"] = self.speech.state().await?;
        Ok(status)
    }

    pub(super) async fn read_settings(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let request = field(msg, "request_id");
        if kind == "config:get" {
            let mut status = self.configuration(peer.pinned.is_none()).await?;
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
            _ => self.input_meter(id, request, &current, &catalog).await?,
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
                send(out, self.model_configuration().await?).await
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
        id: &str,
        guard: Admission,
    ) -> Result<Value> {
        let id = id.to_owned();
        if field(msg, "type") == "reasoning:effort:set" {
            let effort = field(msg, "effort").to_ascii_lowercase();
            ensure!(
                !effort.is_empty()
                    && effort.len() <= 24
                    && msg.get("scope").is_none_or(|scope| scope == "session")
                    && [
                        "model",
                        "mode",
                        "provider",
                        "reasoning_effort",
                        "reasoning_enabled"
                    ]
                    .iter()
                    .all(|key| msg.get(key).is_none()),
                "invalid reasoning choice"
            );
            let host = self.clone();
            return self
                .db(move |store| {
                    let _guard = guard;
                    ensure!(!store.is_gateway(&id)?, "gateway settings are pinned");
                    let mut pinned = store.model_route(&id)?.context("no model selected")?;
                    ensure!(pinned["mode"] == "cloud", "unsupported reasoning effort");
                    pinned["reasoning_effort"] = effort.into();
                    let route = host
                        .catalog
                        .normalized_route(&pinned)
                        .context("unsupported reasoning effort")?;
                    ensure!(route == pinned, "model pin changed");
                    store.set_model_route(&id, &route)?;
                    Ok(route)
                })
                .await;
        }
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
        let effort = field(msg, "type") == "reasoning:effort:set";
        if !effort && !field(msg, "scope").eq_ignore_ascii_case("session") {
            return self.change_default(peer, msg).await;
        }
        let request = field(msg, "request_id");
        let id = match (effort, msg.get("id")) {
            (true, None) => peer.viewed.as_str(),
            _ => field(msg, "id"),
        };
        let out = &peer.out;
        let mut ack = json!({"type":"session:settings:ack","request_id":request,"session_id":id,
                    "operation":msg["type"],"status":"rejected","error":if effort {"unsupported_reasoning_effort"} else {"model_unavailable"}});
        if !request.is_empty()
            && !id.is_empty()
            && request.chars().count() <= 512
            && ["session_id", "chat_id"]
                .iter()
                .all(|key| msg.get(key).is_none_or(|v| v == "" || v == id))
        {
            if let Ok(guard) = Admission::reserve(self, id, peer, "") {
                if let Ok(route) = self.apply_session_model(peer, msg, id, guard).await {
                    if !effort {
                        self.usage.lock().unwrap().remove(id);
                    }
                    ack["status"] = "applied".into();
                    ack["route"] = route;
                    ack.as_object_mut().unwrap().remove("error");
                }
            } else {
                ack["error"] = "session_busy".into()
            }
        }
        let refresh = effort && ack["status"] == "applied";
        send(out, ack).await?;
        if refresh {
            self.read_settings(peer, &json!({"type":"chat:context","id":id}))
                .await?;
        }
        Ok(())
    }
}
