mod compaction;
mod providers;
mod switch;

use super::{catalog::SAVE_FAILED, field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

fn config(route: &Value, prewarm: bool, local: Value) -> Value {
    json!({"type":"config","mode":route["mode"].as_str().unwrap_or("local"),"provider":field(route,"provider"),
        "providers":[],"has_key":false,
        "local_engine_wanted":route["mode"]=="local" || prewarm,"local_prewarm":prewarm,"cloud_model":field(route,"model"),
        "model_ready":super::model_ready(route, &local),"engine_ready":local["ready"]==true,"local":local})
}

pub(super) struct Navigation<'a> {
    pub(super) request: &'a str,
    pub(super) requested: Option<&'a str>,
}

impl Navigation<'_> {
    pub(super) fn outcome(&self, sid: &str) -> Value {
        let status = match self.requested {
            None => "created",
            Some(id) if id == sid => "switched",
            Some(_) => "fallback",
        };
        json!({"request_id":self.request,"requested_id":self.requested.unwrap_or_default(),
               "effective_id":sid,"status":status})
    }

    pub(super) async fn reject(&self, peer: &Peer, error: &str) -> Result<()> {
        let kind = if self.requested.is_some() {
            "chat:switch:result"
        } else {
            "chat:new:result"
        };
        send(
            &peer.out,
            json!({"type":kind,"status":"rejected","error":error,
            "request_id":self.request,"requested_id":self.requested.unwrap_or_default(),
            "effective_id":peer.viewed}),
        )
        .await
    }
}

impl Native {
    pub(super) async fn navigate(&self, peer: &mut Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let id = field(msg, "id");
        let request = field(msg, "request_id");
        let pinned = peer.pinned.as_deref();
        let new = kind == "chat:session:new";
        let nav = Navigation {
            request,
            requested: (!new).then_some(id),
        };
        if !new {
            return self.session(peer, id, Some(nav)).await;
        }
        let key = request.to_string();
        let selected = id.to_owned();
        let default = self.catalog.new_chat_route();
        let detached = pinned.is_some();
        let result = self
            .db(move |s| {
                if detached {
                    return s.head(&selected);
                }
                s.create_with_default("", &key, &default)
            })
            .await;
        let Ok(next) = result else {
            return nav.reject(peer, "session_unavailable").await;
        };
        self.list(peer).await?;
        self.session(peer, &next.session_id, (!request.is_empty()).then_some(nav))
            .await
    }

    pub(super) async fn model_configuration(self: &Arc<Self>) -> Result<Value> {
        self.configuration(true).await
    }

    async fn configuration(self: &Arc<Self>, main: bool) -> Result<Value> {
        let host = self.clone();
        let mut status =
            tokio::task::spawn_blocking(move || providers::snapshot(&host.catalog, main)).await?;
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
                Err(_) if kind=="model:options"=>return send(&peer.out,json!({"type":"model:options:error","session_id":id,"request_id":request,"error":"unknown_session"})).await,
                Err(error) => return Err(error),
            };
        let catalog = self
            .catalog
            .for_session(&self.store, id, &current)
            .unwrap_or_else(|_| self.catalog.snapshot());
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
                let mut result = json!({"type":"model:options","schema":"variant1.model-options.v1",
                "session_id":id,"request_id":request,"current":current,"default":default,
                "local_default_guard":peer.pinned.is_none(),
                "default_source":source,"local_model":self.catalog.local.default_model(),"providers":catalog.providers_for(&current, peer.pinned.is_none().then_some(id))});
                if !self.trial && peer.pinned.is_none() && catalog.go_listing_needed() {
                    result["go_listing_needed"] = true.into();
                }
                result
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

    async fn apply_effort(
        self: &Arc<Self>,
        msg: &Value,
        id: &str,
        guard: Admission,
        main: bool,
    ) -> Result<Value> {
        let id = id.to_owned();
        let effort = field(msg, "effort").to_ascii_lowercase();
        let binding = msg.get("expected_account_binding").cloned();
        ensure!(main || binding.is_none(), "invalid account choice");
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
        self.db(move |store| {
            let _guard = guard;
            ensure!(!store.is_gateway(&id)?, "gateway settings are pinned");
            let mut pinned = store.model_route(&id)?.context("no model selected")?;
            ensure!(pinned["mode"] == "cloud", "unsupported reasoning effort");
            // An effort edit cannot authorize an account switch. Verify the
            // chat's old receipt before changing the route, then check the
            // supplied binding both here and in the locked save.
            let owner = host.catalog.for_session(&store, &id, &pinned)?;
            pinned["reasoning_effort"] = effort.into();
            if let Some(binding) = binding {
                pinned["expected_account_binding"] = binding;
            }
            owner.check_choice(&id, &pinned)?;
            host.catalog.save_session(&store, &id, &pinned)
        })
        .await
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
            && msg.get("expected_local_model").is_none()
            && ["session_id", "chat_id"]
                .iter()
                .all(|key| msg.get(key).is_none_or(|v| v == "" || v == id))
        {
            if let Ok(guard) = Admission::reserve(self, id, peer, "") {
                if !effort {
                    let Ok(permit) = self.waiters.clone().try_acquire_owned() else {
                        ack["error"] = "session_busy".into();
                        drop(guard);
                        return send(out, ack).await;
                    };
                    let native = self.clone();
                    let main = peer.pinned.is_none();
                    let choice = msg.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = native.finish_switch(guard, main, choice, ack).await;
                    });
                    return Ok(());
                }
                if let Ok(route) = self
                    .apply_effort(msg, id, guard, peer.pinned.is_none())
                    .await
                {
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
