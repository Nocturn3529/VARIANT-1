use super::{field, send, Admission, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;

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
        let default = self.catalog.default.clone();
        let detached = pinned.is_some();
        let result = self
            .db(move |s| {
                if detached {
                    return s.head(&selected);
                }
                if !new {
                    return s.select(&selected);
                }
                let head = s.create("", &key)?;
                if head.head_node_id.is_empty()
                    && !default.is_null()
                    && s.model_route(&head.session_id)?.is_none()
                {
                    s.set_model_route(&head.session_id, &default)?;
                }
                Ok(head)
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
        let id = [field(msg, "session_id"), field(msg, "id"), &peer.viewed]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let target = id.to_owned();
        let selected = self
            .db(move |s| {
                Ok((
                    s.head(&target)?.head_node_id.is_empty(),
                    s.model_route(&target)?,
                ))
            })
            .await;
        let current =
            match selected {
                Ok((_, Some(route))) => route,
                Ok((true, None)) => self.catalog.default.clone(),
                Ok((false, None)) => Value::Null,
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
            "model:options" => json!({"type":"model:options","session_id":id,"request_id":request,
                "current":current,"default":self.catalog.default,"local_model":"","providers":self.catalog.providers}),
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

    pub(super) async fn change_model(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let id = field(msg, "id");
        let out = &peer.out;

        let mut ack = json!({"type":"session:settings:ack","request_id":request,"session_id":id,
                    "operation":"mode:set","status":"rejected","error":"model_unavailable"});
        if msg["scope"] == "session"
            && self.catalog.resolve(msg).is_some()
            && !request.is_empty()
            && request.chars().count() <= 512
            && (field(msg, "session_id").is_empty() || field(msg, "session_id") == id)
        {
            if let Ok(guard) = Admission::reserve(self, id, peer, "") {
                let route = json!({"mode":"cloud","provider":field(msg,"provider"),"model":field(msg,"model"),
                            "reasoning_effort":field(msg,"reasoning_effort")});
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
