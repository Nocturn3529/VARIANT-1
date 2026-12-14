use super::{field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const BUSY: &str = "Finish or cancel the active turn before changing mutation authority.";
const FROZEN: &str = "Mutation authoring is frozen by the operator.";
const ROUTE: &str = "Choose a supported model for this chat before enabling mutation.";
const CHECKPOINT: &str = "Resolve pending or unavailable checkpoints before enabling mutation.";
const UNAVAILABLE: &str =
    "Mutation status is unavailable. Refresh this chat to check its current authority.";
const STALE: &str = "Mutation authority changed. Refresh the chat before making another change.";

fn slots(status: &Value) -> Vec<Value> {
    let probation = status["probation"].as_array();
    status["active"].as_array().into_iter().flatten().map(|row| {
        let observed = probation.and_then(|items| items.iter().find(|item| {
            item["slot_id"] == row["slot_id"] && item["version"] == row["version"]
        }));
        json!({"slot_id":row["slot_id"],"slot_version":row["version"],"draft_id":row["draft_id"],
               "probation":observed.cloned().unwrap_or_else(||json!({}))})
    }).collect()
}

fn runtime_gate(auth: &Value, qualified: bool, settled: bool) -> Option<&'static str> {
    if auth["write_enabled"] == true {
        None
    } else if auth["operator_allowed"] != true {
        Some(FROZEN)
    } else if !settled {
        Some(CHECKPOINT)
    } else if !qualified {
        Some(ROUTE)
    } else {
        None
    }
}

impl Native {
    fn mutation_model_available(&self, sid: &str, route: &Value) -> bool {
        if route["mode"] == "local" {
            return self.catalog.profile_for(route).is_some();
        }
        self.catalog
            .for_session(&self.store, sid, route)
            .is_ok_and(|view| view.projection_route(route).is_some())
    }

    pub(super) async fn snapshot(&self, sid: &str) -> Value {
        let tools = self.tools.clone();
        let chat = sid.to_string();
        let result = self
            .db(move |store| {
                let status = tools.mutation_status(&chat, 1)?;
                let settled = status["authority"]["write_enabled"] == true
                    || store.mutation_preflight(&chat).is_ok();
                Ok((status, store.model_route(&chat)?, settled))
            })
            .await;
        let available = result.is_ok();
        let (status, route, settled) = result.unwrap_or_default();
        let authority = &status["authority"];
        let qualify = || {
            route
                .as_ref()
                .is_some_and(|r| self.mutation_model_available(sid, r))
        };
        let qualified = if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(qualify)
        } else {
            qualify()
        };
        let identity = sid.to_owned();
        let budget = self
            .record(move |ledger| ledger.budget_state(&identity))
            .await
            .unwrap_or_else(|_| json!({"budget_blocker":"runtime_unavailable"}));
        let runtime = self.kernels.status(sid).unwrap_or_default();
        let active = self.active.lock().unwrap();
        let turn = active.get(sid).filter(|r| !r.ticket.is_empty());
        let pause = turn
            .map(|r| r.pause.snapshot(sid, &r.id, &r.admission))
            .unwrap_or_default();
        let reason = if !available {
            Some(UNAVAILABLE)
        } else if active.contains_key(sid)
            || matches!(field(&runtime, "state"), "busy" | "starting")
        {
            Some(BUSY)
        } else {
            runtime_gate(authority, qualified, settled)
        };
        json!({"chat_id":sid,"kernel":runtime,"busy":turn.is_some(),"active_run_id":turn.map(|r|&r.id),
            "pause_state":pause["state"].as_str().unwrap_or("idle"),"pause_revision":pause["pause_revision"].as_u64().unwrap_or_default(),
            "active_admission_id":turn.map(|r|&r.admission),"action_surface":"trusted-local.v1",
            "continuation_state":budget["continuation_state"],"budget_blocker":budget["budget_blocker"],
            "budget_limits":budget["budget_limits"],"budget_used":budget["budget_used"],
            "mutation_toggle_available":reason.is_none(),"mutation_toggle_locked":!available,
            "mutation_toggle_reason":reason.unwrap_or_default(),
            "mutation_enabled":authority["write_enabled"]==true,
            "mutation_effective_enabled":authority["effective_write_enabled"]==true && qualified,
            "mutation_authority_revision":authority["authority_revision"].as_u64().unwrap_or_default(),
            "active_slots":slots(&status)})
    }

    async fn apply_mutation(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        sid: &str,
    ) -> Result<Value> {
        ensure!(
            !sid.is_empty()
                && ["id", "chat_id", "session_id"]
                    .iter()
                    .all(|key| { msg.get(key).is_none_or(|value| value == sid || value == "") }),
            "unknown session"
        );
        let enabled = msg["enabled"]
            .as_bool()
            .context("mutation enabled must be a boolean")?;
        let revision = msg["expected_revision"]
            .as_u64()
            .context("mutation expected_revision must be a non-negative integer")?;
        let guard = Admission::reserve(self, sid, peer, "").map_err(|_| anyhow::anyhow!(BUSY))?;
        let chat = sid.to_owned();
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let store = &host.store;
            store.head(&chat).context("unknown session")?;
            let status = host.tools.mutation_status(&chat, 1).context(UNAVAILABLE)?;
            let auth = &status["authority"];
            ensure!(auth["authority_revision"] == revision, STALE);
            ensure!(
                !matches!(
                    field(&host.kernels.status(&chat).context(UNAVAILABLE)?, "state"),
                    "busy" | "starting"
                ),
                BUSY
            );
            if enabled && auth["write_enabled"] != true {
                let qualified = store
                    .model_route(&chat)
                    .context(ROUTE)?
                    .is_some_and(|route| host.mutation_model_available(&chat, &route));
                if let Some(blocker) =
                    runtime_gate(auth, qualified, store.mutation_preflight(&chat).is_ok())
                {
                    anyhow::bail!(blocker)
                }
            }
            let actor = json!({"kind":"user","id":"chat_composer:user"});
            host.tools
                .set_mutation(&chat, enabled, revision, &actor)
                .map_err(|error| match error.to_string().as_str() {
                    "mutation_authority_changed" => anyhow::anyhow!(STALE),
                    "mutation_frozen" => anyhow::anyhow!(FROZEN),
                    _ => anyhow::anyhow!(UNAVAILABLE),
                })
        })
        .await
        .context(UNAVAILABLE)?
    }

    pub(super) async fn change_mutation(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let sid = [field(msg, "id"), field(msg, "session_id"), &peer.viewed]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let request = field(msg, "request_id")
            .chars()
            .take(200)
            .collect::<String>();
        let reply = match self.apply_mutation(peer, msg, sid).await {
            Ok(value) => {
                json!({"type":"chat:runtime:mutation:set:done","id":sid,"request_id":request,
                "enabled":value["mutation_enabled"],"effective_enabled":value["effective_write_enabled"],
                "authority_revision":value["authority_revision"],"result":value})
            }
            Err(error) => {
                json!({"type":"chat:runtime:mutation:set:rejected","id":sid,"request_id":request,
                "enabled":msg["enabled"].as_bool().unwrap_or(false),"error":error.to_string()})
            }
        };
        send(&peer.out, reply).await?;
        let id = sid.to_owned();
        if let Some(mut session) = self.db(move |store| store.get(&id)).await? {
            session["session_controls"] = self.policy.snapshot();
            session["runtime"] = self.snapshot(sid).await;
            send(&peer.out, json!({"type":"chat:session","session":session})).await?;
        }
        Ok(())
    }
}
