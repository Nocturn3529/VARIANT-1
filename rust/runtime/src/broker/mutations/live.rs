use super::*;
use crate::{
    bridge::InvokeFuture,
    execution_store::new_execution_id,
    mutation_worker::{self, ProxyCall, ProxyHandler},
};
use std::time::Instant;
use tokio::sync::Mutex;

#[derive(Default)]
struct ProxyProgress {
    completed_effect: bool,
    unconfirmed: bool,
}

#[derive(Clone)]
struct Proxies {
    engine: Engine,
    lease: Lease,
    parent: ToolCall,
    contracts: Arc<Value>,
    progress: Arc<Mutex<ProxyProgress>>,
}

impl Proxies {
    fn handler(&self, grant: &Arc<Grant>) -> ProxyHandler {
        let grant = grant.clone();
        let owner = self.clone();
        Arc::new(move |request, signal| {
            let owner = owner.clone();
            let grant = grant.clone();
            Box::pin(async move {
                let result = owner.invoke(&grant, request, signal).await;
                Ok(match result {
                    Ok(reply) => reply,
                    Err(error) => json!({"ok":false,"error":error.to_string()}),
                })
            })
        })
    }

    async fn invoke(
        &self,
        grant: &Arc<Grant>,
        request: ProxyCall,
        cancel: Cancellation,
    ) -> Result<Value> {
        let mut progress = self.progress.clone().lock_owned().await;
        ensure!(!cancel.is_cancelled(), "mutation cancelled");
        self.engine.storage.check(&self.lease, false)?;
        let contract = self
            .contracts
            .get(&request.proxy)
            .context("proxy unavailable")?;
        let entry = &contract["ref"];
        ensure!(
            entry["catalog_release_id"] == self.lease.catalog_release_id,
            "stale_catalog_release"
        );
        let alias = entry["capability_id"]
            .as_str()
            .context("invalid proxy contract")?;
        ensure!(
            !matches!(alias, "session" | "toolbelt"),
            "control proxy unavailable"
        );
        let mut args = request.arguments;
        let fields = args.as_object_mut().context("invalid proxy arguments")?;
        ensure!(
            !fields.contains_key("__mutation_method"),
            "reserved proxy argument"
        );
        if let Some(fixed) = contract["fixed_arguments"].as_object() {
            fields.extend(fixed.clone());
        }
        if contract["argument_envelope"] == true {
            args = json!({"arguments":args});
        }
        let mut call = self.parent.clone();
        call.args = args;
        call.alias = alias.to_owned();
        call.origin["nested_call_id"] = request.request_id.into();
        call.metadata = Arc::default();
        call.route = if alias == MUTATION_HANDLER {
            let mut route = Route::new(entry)?;
            route.chain = self
                .parent
                .route
                .as_ref()
                .context("missing parent route")?
                .chain
                .clone();
            Some(route)
        } else {
            None
        };
        let effectful = if alias == "run_command" {
            !matches!(call.args["mode"].as_str(), Some("processes" | "terminals"))
        } else {
            !matches!(contract["effect_class"].as_str(), Some("read" | "pure"))
        };
        let operation = grant.nested(call, cancel);
        let mut reply = tokio::spawn(async move {
            let previous = progress.unconfirmed;
            progress.unconfirmed |= effectful;
            let reply = operation.await?;
            progress.unconfirmed = previous || reply["error"]["may_have_applied"] == true;
            if effectful && reply["ok"] == true {
                let settled = reply["receipt"]["status"] == "ok";
                progress.completed_effect |= settled;
                progress.unconfirmed |= !settled;
            }
            Ok::<_, anyhow::Error>(reply)
        })
        .await??;
        let mut answer = json!({"ok":reply["ok"],"receipt_id":reply["receipt"]["receipt_id"]});
        if reply["ok"] == true {
            answer["result"] = reply["result"].take();
        } else {
            answer["error"] = reply["error"]["message"].take();
        }
        Ok(answer)
    }
}

impl Grant {
    fn nested(self: &Arc<Self>, call: ToolCall, cancel: Cancellation) -> InvokeFuture {
        let grant = self.clone();
        Box::pin(async move { Ok(grant.admitted(call, cancel).await) })
    }

    pub(super) async fn first_call(
        self: &Arc<Self>,
        engine: &Engine,
        parent: &ToolCall,
        report: &Value,
        invoke: &Value,
        cancel: Cancellation,
    ) -> Result<(Value, Value)> {
        let draft_id = report["draft_id"]
            .as_str()
            .context("missing mutation draft")?;
        let route = Route::new(report)?;
        let lease = self.mutation_lease(engine, false).await?;
        ensure!(
            report["mount_revision"] == lease.mount_revision,
            "mount_conflict"
        );
        let draft = engine
            .storage
            .active_for(&lease, &route.slot, route.version, "")?;
        ensure!(draft["draft_id"] == draft_id, "stale_mutation_ref");
        let mut args = invoke.clone();
        ensure!(
            args.get("__mutation_method").is_none(),
            "reserved mutation argument"
        );
        if draft["declared_kind"] == "method" {
            args["__mutation_method"] = draft["alias"].clone();
        }
        let mut call = parent.clone();
        call.route = Some(route);
        call.overlay_revision = lease.overlay_revision;
        call.alias = MUTATION_HANDLER.into();
        call.args = json!({"arguments":args});
        call.origin["nested_call_id"] = new_execution_id("mutation-first-use")?.into();
        call.metadata = Arc::default();
        let qualified = report["invocation"]["qualified_name"]
            .as_str()
            .context("missing mutation alias")?;
        let target = json!({"alias":draft["alias"],"qualified_alias":qualified,"namespace":qualified.split('.').next(),
            "category_id":draft["category_id"],"position":draft["position"],"catalog_release_id":draft["catalog_release_id"],
            "slot_id":draft["slot_id"],"slot_version":draft["version"],"session_local":true,"declared_kind":draft["declared_kind"]});
        let answer = self.nested(call, cancel).await?;
        Ok((answer, target))
    }

    pub(super) async fn live(
        self: &Arc<Self>,
        engine: &Engine,
        mut call: ToolCall,
        cancel: Cancellation,
    ) -> Result<(Value, Value)> {
        let mut raw = call.args["arguments"].clone();
        let method = raw
            .as_object_mut()
            .context("invalid mutation arguments")?
            .remove("__mutation_method")
            .map(|value| {
                value
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .context("invalid mutation method")
            })
            .transpose()?
            .unwrap_or_default();
        let lease = self.mutation_lease(engine, false).await?;
        let route = call.route.as_mut().context("missing mutation slot")?;
        let key = (route.slot.clone(), route.version, method.clone());
        ensure!(
            route.chain.len() < 16 && !route.chain.contains(&key),
            "cyclic mutation dependency"
        );
        route.chain.push(key);
        let owner = engine.clone();
        let snapshot = lease.clone();
        let (slot, version, name) = (route.slot.clone(), route.version, method.clone());
        let (draft, contracts, request) = spawn_blocking(move || {
            let draft = owner.storage.active_for(&snapshot, &slot, version, &name)?;
            ensure!(
                (draft["declared_kind"] == "method") == !name.is_empty(),
                "stale_mutation_ref"
            );
            let arguments = contract::normalize_arguments(&draft["schema"], &raw)?;
            let source = owner.author.source(&snapshot.chat_id, &draft)?;
            let contracts = owner.author.contracts(&snapshot, &draft)?;
            let request = json!({"mode":"execute","source":source,"arguments":arguments,
                "proxy_contracts":contract::worker_proxy_contracts(&contracts)});
            Ok::<_, anyhow::Error>((draft, contracts, request))
        })
        .await??;
        let mut request = request;
        request["workspace_roots"] = call.workspace_root_ids.clone();
        let proxies = Proxies {
            engine: engine.clone(),
            lease: lease.clone(),
            parent: call.clone(),
            contracts: Arc::new(contracts),
            progress: Arc::default(),
        };
        let start = Instant::now();
        engine.storage.check(&lease, false)?;
        let response = engine
            .client
            .run(request, proxies.handler(self), &cancel)
            .await;
        let answer = match tokio::time::timeout(std::time::Duration::from_secs(3), proxies.progress.lock()).await
        {
            Ok(progress) if !progress.unconfirmed => match response {
                Ok(report) => report,
                Err(error) if progress.completed_effect => failure(
                    mutation_worker::error_code(&error),
                    format!("A nested operation completed before the mutation failed. Check its effects before retrying. {error}"),
                    true,
                ),
                Err(error) => failure(mutation_worker::error_code(&error), error, false),
            },
            _ => failure(
                "unknown_effect",
                "Nested mutation result could not be confirmed",
                true,
            ),
        };
        let ok = answer["ok"] == true;
        let observed = answer
            .get("observed_calls")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let dependencies = contract::merge_observed_dependencies(
            &draft["dependencies"],
            &proxies.contracts,
            &observed,
        );
        let mut record = call.origin.clone();
        let data = json!({"slot_id":draft["slot_id"],"version":draft["version"],"method":method,"draft_id":draft["draft_id"],
            "ok":ok,"error":answer["error"],"result":answer["result"],"observed_calls":observed,"dependencies":dependencies,
            "duration_ms":start.elapsed().as_secs_f64()*1000.0});
        record
            .as_object_mut()
            .unwrap()
            .extend(data.as_object().unwrap().clone());
        let storage = engine.storage.clone();
        let observation = spawn_blocking(move || storage.invocation(&lease, &record))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|v| v)
            .map_err(|_| super::super::unknown_effect("mutation outcome receipt not confirmed"))?;
        let reply = if ok {
            json!({"ok":true,"result":answer["result"]})
        } else {
            answer
        };
        Ok((reply, json!({"mutation_invocation":observation})))
    }
}
