mod descriptor;
mod request;
mod result;

use crate::artifacts::ArtifactStore;
use crate::bridge::{Cancellation, InvokeFuture};
use crate::broker::{unknown_effect, ToolCall, ToolRegistry};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Semaphore;

type Deliver = dyn Fn(&ToolCall, Value) -> Result<()> + Send + Sync;
type Route = dyn Fn(ToolCall, Value, Cancellation) -> InvokeFuture + Send + Sync;

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn nonce() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("Desktop identity unavailable."))?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}

#[derive(Default)]
struct Live {
    windows: Vec<Value>,
    view: Value,
}

struct Scope {
    run: String,
    generation: u64,
    owner: Value,
    revoke: Cancellation,
    live: Live,
}

impl Scope {
    fn current(&self, call: &ToolCall) -> bool {
        self.run == call.run_id
            && self.generation == call.generation
            && self.owner == call.owner
            && !self.revoke.is_cancelled()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.revoke.cancel();
    }
}

struct Inner {
    store: Arc<ArtifactStore>,
    route: Arc<Route>,
    scopes: Mutex<HashMap<String, Scope>>,
    gate: Semaphore,
}

#[derive(Clone)]
pub struct Computer(Arc<Inner>, Option<Arc<Deliver>>);

fn uncertain(writes: bool) -> anyhow::Error {
    if writes {
        unknown_effect(
            "Desktop delivery is unconfirmed. Observe again before taking another action.",
        )
    } else {
        anyhow::anyhow!("Desktop observation was not confirmed.")
    }
}

impl Computer {
    pub fn new(
        store: Arc<ArtifactStore>,
        route: impl Fn(ToolCall, Value, Cancellation) -> InvokeFuture + Send + Sync + 'static,
    ) -> Self {
        Self(
            Arc::new(Inner {
                store,
                route: Arc::new(route),
                scopes: Mutex::default(),
                gate: Semaphore::new(1),
            }),
            None,
        )
    }

    pub fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        let this = self.clone();
        registry.register(descriptor::descriptor(), move |call, cancel| {
            let worker = this.clone();
            Box::pin(async move { worker.execute(call, cancel).await })
        })
    }

    fn scopes(&self) -> MutexGuard<'_, HashMap<String, Scope>> {
        self.0.scopes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn revoke(&self, chat: &str) -> bool {
        self.scopes().remove(chat).is_some()
    }

    pub fn finish(&self, chat: &str, run: &str) -> bool {
        let mut scopes = self.scopes();
        if scopes.get(chat).is_some_and(|s| s.run == run) {
            scopes.remove(chat);
            return true;
        }
        false
    }

    pub fn with_image_delivery(
        mut self,
        callback: impl Fn(&ToolCall, Value) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.1 = Some(Arc::new(callback));
        self
    }
    pub fn visible(s: &str) -> bool {
        request::visible(s)
    }

    fn prepare(&self, call: &ToolCall) -> Result<(Value, Live, Cancellation)> {
        ensure!(
            call.alias == "computer"
                && !call.chat_id.is_empty()
                && !call.run_id.is_empty()
                && call.generation > 0
                && call.origin["chat_id"] == call.chat_id
                && call.origin["run_id"] == call.run_id
                && call.owner["scope"]["chat_id"] == call.chat_id
                && call.owner["scope"]["kernel_generation"] == call.generation,
            "Desktop operation requires an active owner."
        );
        let mut scopes = self.scopes();
        if !scopes.get(&call.chat_id).is_some_and(|s| s.current(call)) {
            scopes.insert(
                call.chat_id.clone(),
                Scope {
                    run: call.run_id.clone(),
                    generation: call.generation,
                    owner: call.owner.clone(),
                    revoke: Cancellation::default(),
                    live: Live::default(),
                },
            );
        }
        let scope = scopes.get_mut(&call.chat_id).unwrap();
        let mut private = request::prepare(&scope.live, &call.args)?;
        private["binding"]["chat_id"] = call.chat_id.clone().into();
        private["binding"]["run_id"] = call.run_id.clone().into();
        private["binding"]["generation"] = call.generation.into();
        let old = std::mem::take(&mut scope.live);
        Ok((private, old, scope.revoke.clone()))
    }

    async fn execute(&self, call: ToolCall, cancel: Cancellation) -> Result<Value> {
        let _gate = self
            .0
            .gate
            .try_acquire()
            .context("Another desktop operation is pending.")?;
        ensure!(!cancel.is_cancelled(), "Desktop operation cancelled.");
        let (request, old, revoke) = self.prepare(&call)?;
        let writes = !matches!(
            field(&request, "action"),
            "list_windows" | "observe" | "focus"
        );
        let route = (self.0.route)(call.clone(), request.clone(), cancel.clone());
        let mut response = tokio::select! {
            biased;
            _=revoke.cancelled()=>{cancel.cancel();return Err(uncertain(writes))},
            _=cancel.cancelled()=>return Err(uncertain(writes)),
            v=route=>v.map_err(|_|uncertain(writes))?,
        };
        if response["operation_id"] != request["operation_id"] {
            return Err(uncertain(writes));
        }
        if response["ok"] != true {
            if response["ok"] == false
                && response.get("input_sent").is_none_or(|v| v == false)
                && response
                    .get("effect")
                    .is_none_or(|v| v == "refused" || v == "none")
                && matches!(field(&response, "phase"), "denied" | "stale")
            {
                anyhow::bail!(
                    "Desktop operation declined or target no longer current. No input was sent."
                );
            }
            return Err(uncertain(writes));
        }
        if response
            .get("input_sent")
            .is_some_and(|sent| sent != writes)
            || response.get("effect").is_some_and(|v| v != "confirmed")
            || response.get("phase").is_some_and(|v| v != "complete")
        {
            return Err(uncertain(writes));
        }
        let (live, result, image) = if request["action"] == "list_windows" {
            let (windows, payload) = result::windows(&request, &response)?;
            (windows, payload, Value::Null)
        } else {
            let store = self.0.store.clone();
            let origin = call.clone();
            let stop = revoke.clone();
            let cancelled = cancel.clone();
            tokio::task::spawn_blocking(move || {
                ensure!(
                    !stop.is_cancelled() && !cancelled.is_cancelled(),
                    "Desktop view expired."
                );
                let (live, payload) = result::view(store, &origin, &request, &response, old)?;
                Ok::<_, anyhow::Error>((live, payload, response["data_b64"].take()))
            })
            .await
            .map_err(|_| uncertain(writes))?
            .map_err(|_| uncertain(writes))?
        };
        if let (Some(deliver), Value::String(body)) = (&self.1, image) {
            if revoke.is_cancelled()
                || cancel.is_cancelled()
                || !self
                    .scopes()
                    .get(&call.chat_id)
                    .is_some_and(|scope| scope.current(&call))
            {
                return Err(uncertain(writes));
            }
            let mut image = json!({"media_type":"image/png"});
            image["data_b64"] = Value::String(body);
            deliver(&call, image).map_err(|_| uncertain(writes))?;
        }
        let mut scopes = self.scopes();
        let Some(scope) = scopes.get_mut(&call.chat_id).filter(|scope| {
            scope.current(&call) && !revoke.is_cancelled() && !cancel.is_cancelled()
        }) else {
            return Err(uncertain(writes));
        };
        scope.live = live;
        Ok(result)
    }
}
