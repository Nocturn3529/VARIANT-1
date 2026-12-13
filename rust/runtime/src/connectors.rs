mod bindings;
mod ledger;
mod protocol;
mod transport;

use crate::{
    artifacts::canonical,
    bridge::{Cancellation, InvokeFuture},
    broker::{ToolCall, ToolRegistry},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
pub use bindings::descriptor;
use bindings::{compact, conclude, pack, scope};
use ledger::Ledger;
use protocol::Session;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{watch, Mutex as AsyncMutex, OwnedMutexGuard},
    task::{spawn_blocking, JoinSet},
    time::timeout,
};
use unicode_casefold::UnicodeCaseFold;

const MAX_FRAME: usize = 8 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(120);
const MAX_SESSIONS: usize = 64;

pub type Resolver = Arc<dyn Fn(&str) -> Result<Vec<Value>> + Send + Sync>;
pub type PluginCall = Arc<dyn Fn(ToolCall, Value, Cancellation) -> InvokeFuture + Send + Sync>;
type Pool = HashMap<(String, String), Arc<AsyncMutex<Option<Session>>>>;

#[derive(Clone)]
pub struct Connectors {
    inner: Arc<Inner>,
    plugins: Option<(Resolver, PluginCall)>,
}

struct Inner {
    resolve: Resolver,
    ledger: Ledger,
    key: [u8; 32],
    sessions: Mutex<Pool>,
    active: Mutex<HashMap<String, Cancellation>>,
    closed: watch::Sender<bool>,
}

struct Active<'a> {
    inner: &'a Inner,
    key: String,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.inner.active.lock() {
            active.remove(&self.key);
        }
    }
}

#[derive(Debug)]
struct Error(&'static str, &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

impl std::error::Error for Error {}

fn err(code: &'static str, message: &'static str) -> anyhow::Error {
    Error(code, message).into()
}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    error.downcast_ref::<Error>().map_or("tool_error", |e| e.0)
}

fn stale() -> anyhow::Error {
    err(
        "stale_mcp_handle",
        "MCP lease has changed. Call schema() to get a replacement or search again.",
    )
}

fn cancelled() -> anyhow::Error {
    err("cancelled", "Connector operation cancelled")
}

fn uncertain() -> anyhow::Error {
    err(
        "unknown_effect",
        "MCP invocation could not be confirmed. Do not repeat the operation.",
    )
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing connector {field}"))
}

fn optional<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    match value.get(field) {
        Some(Value::String(value)) => Ok(value),
        None | Some(Value::Null) => Ok(""),
        _ => bail!("invalid connector {field}"),
    }
}

fn boolean(value: &Value, field: &str, default: bool) -> Result<bool> {
    match value.get(field) {
        None => Ok(default),
        Some(Value::Bool(v)) => Ok(*v),
        _ => bail!("invalid connector {field}"),
    }
}

fn only(value: &Value, fields: &[&str]) -> Result<()> {
    ensure!(
        value
            .as_object()
            .is_some_and(|m| m.keys().all(|k| fields.contains(&k.as_str()))),
        "invalid connector arguments"
    );
    Ok(())
}

fn digest(value: Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value)?)))
}

fn matches(query: &str, row: &Value, fields: &[&str]) -> bool {
    query.is_empty()
        || fields
            .iter()
            .filter_map(|key| row[key].as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .case_fold()
            .collect::<String>()
            .contains(query)
}

impl Connectors {
    pub fn open(data_root: &Path, resolve: Resolver) -> Result<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|_| anyhow!("connector identity unavailable"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                resolve,
                key,
                ledger: Ledger::open(data_root)?,
                sessions: Mutex::default(),
                active: Mutex::default(),
                closed: watch::channel(false).0,
            }),
            plugins: None,
        })
    }

    pub fn with_plugins(mut self, resolve: Resolver, invoke: PluginCall) -> Self {
        self.plugins = Some((resolve, invoke));
        self
    }

    pub fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        let service = self.clone();
        registry.register(descriptor(), move |call, cancel| {
            let service = service.clone();
            Box::pin(async move { service.run(call, cancel).await })
        })?;
        let service = self.clone();
        let control = self.clone();
        registry.register_handles(
            "connectors",
            move |call, cancel| {
                let service = service.clone();
                Box::pin(async move { service.run(call, cancel).await })
            },
            move |call| control.control(call, false).unwrap_or(false),
        )
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.inner.closed.send_replace(true);
        let sessions = std::mem::take(
            &mut *self
                .inner
                .sessions
                .lock()
                .map_err(|_| anyhow!("MCP session registry unavailable"))?,
        );
        let mut closing = JoinSet::new();
        for session in sessions.into_values() {
            closing.spawn(async move {
                if let Some(current) = session.lock().await.take() {
                    current.close().await
                }
            });
        }
        while let Some(item) = closing.join_next().await {
            item?;
        }
        Ok(())
    }

    async fn stop(&self, cancel: &Cancellation) {
        let mut closed = self.inner.closed.subscribe();
        tokio::select! {
            _=cancel.cancelled()=>{},
            _=closed.wait_for(|v|*v)=>{}
        }
    }

    fn active_key(call: &ToolCall, id: &str) -> Result<String> {
        ensure!(
            !id.trim().is_empty() && id.len() <= 4096,
            "invalid MCP request_id"
        );
        let mut origin = call.origin.clone();
        origin
            .as_object_mut()
            .context("missing connector origin")?
            .remove("nested_call_id");
        required(&origin, "cell_execution_id")?;
        required(&origin, "outer_tool_call_id")?;
        digest(json!([
            scope(call),
            call.run_id,
            origin,
            call.args["handle"],
            id
        ]))
    }

    fn activate<'a>(
        &'a self,
        call: &ToolCall,
        id: &str,
        cancel: &Cancellation,
    ) -> Result<Active<'a>> {
        let key = Self::active_key(call, id)?;
        let mut active = self
            .inner
            .active
            .lock()
            .map_err(|_| anyhow!("MCP request registry unavailable"))?;
        ensure!(!active.contains_key(&key), "duplicate MCP request");
        active.insert(key.clone(), cancel.clone());
        Ok(Active {
            inner: &self.inner,
            key,
        })
    }

    fn control(&self, call: &ToolCall, signal: bool) -> Result<bool> {
        ensure!(
            call.args["handle"]["kind"] == "mcp" && call.args["method"] == "cancel",
            "expected MCP cancellation"
        );
        only(&call.args, &["handle", "method", "arguments"])?;
        only(&call.args["arguments"], &["request_id"])?;
        self.verify(call)?;
        let key = Self::active_key(call, required(&call.args["arguments"], "request_id")?)?;
        let active = self
            .inner
            .active
            .lock()
            .map_err(|_| anyhow!("MCP request registry unavailable"))?;
        if let Some(token) = active.get(&key) {
            if signal {
                token.cancel()
            }
            return Ok(true);
        }
        Ok(false)
    }

    async fn run(&self, call: ToolCall, cancel: Cancellation) -> Result<Value> {
        if *self.inner.closed.borrow() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        let mut result = if call.alias == "connectors" {
            tokio::select! {
                biased;
                _=self.stop(&cancel)=>return Err(cancelled()),
                answer=timeout(DEADLINE,self.search(&call,&cancel))=>answer.context("connector search timed out")??,
            }
        } else {
            only(&call.args, &["handle", "method", "arguments"])?;
            if call.args["method"] == "cancel" {
                return Ok(json!(self.control(&call, true)?));
            }
            let payload = self.verify(&call)?;
            if call.args["handle"]["kind"] == "plugin" {
                self.plugin(call, payload, cancel).await?
            } else {
                self.mcp(&call, payload, &cancel).await?
            }
        };
        pack(&mut result);
        Ok(result)
    }

    async fn resolve(
        &self,
        resolve: &Resolver,
        call: &ToolCall,
        cancel: &Cancellation,
    ) -> Result<Vec<Value>> {
        let resolver = resolve.clone();
        let chat = call.chat_id.clone();
        tokio::select! {
            biased;
            _=self.stop(cancel)=>Err(cancelled()),
            rows=spawn_blocking(move||resolver(&chat))=>rows?.map_err(|_|anyhow!("connector inventory unavailable")),
        }
    }

    async fn servers(
        &self,
        call: &ToolCall,
        cancel: &Cancellation,
    ) -> Result<BTreeMap<String, Value>> {
        let mut rows = BTreeMap::new();
        for row in self.resolve(&self.inner.resolve, call, cancel).await? {
            let id = required(&row, "id")?;
            ensure!(id.len() <= 512, "MCP server identifier too long");
            if let Some(descriptor) = row.get("descriptor") {
                ensure!(
                    row["kind"] == "mcp_server" && descriptor["id"] == id,
                    "invalid MCP server contribution"
                );
                required(&row, "package_digest")?;
            }
            ensure!(
                rows.insert(id.to_owned(), row).is_none(),
                "duplicate MCP server identifier"
            );
        }
        let mut sessions = self
            .inner
            .sessions
            .lock()
            .map_err(|_| anyhow!("MCP session registry unavailable"))?;
        sessions.retain(|(chat, id), session| {
            chat != &call.chat_id || rows.contains_key(id) || Arc::strong_count(session) > 1
        });
        Ok(rows)
    }

    async fn session(
        &self,
        call: &ToolCall,
        row: &Value,
        cancel: &Cancellation,
    ) -> Result<OwnedMutexGuard<Option<Session>>> {
        let key = (call.chat_id.clone(), required(row, "id")?.to_owned());
        let authority = digest(json!([scope(call), row]))?;
        let slot = {
            let mut pool = self
                .inner
                .sessions
                .lock()
                .map_err(|_| anyhow!("MCP session registry unavailable"))?;
            ensure!(!*self.inner.closed.borrow(), "connector service closed");
            if pool.len() >= MAX_SESSIONS && !pool.contains_key(&key) {
                let idle = pool
                    .iter()
                    .find(|(_, v)| Arc::strong_count(v) == 1)
                    .map(|(k, _)| k.clone())
                    .context("MCP session limit reached")?;
                pool.remove(&idle);
            }
            pool.entry(key).or_default().clone()
        };
        let mut guard = tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            lock=slot.lock_owned()=>lock
        };
        if call.args["method"] == "invoke"
            && guard
                .as_ref()
                .is_none_or(|session| session.authority != authority)
        {
            if let Some(session) = guard.take() {
                session.close().await
            }
            return Err(stale());
        }
        let prior = guard.take();
        let connect = async {
            let mut current = match prior {
                Some(session) if session.authority == authority => session,
                old => {
                    if let Some(session) = old {
                        session.close().await
                    }
                    let generation = self.inner.ledger.generation().await?;
                    Session::open(row, &call.cwd, authority, generation).await?
                }
            };
            current.refresh().await?;
            Ok::<_, anyhow::Error>(current)
        };
        let session = tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            result=timeout(DEADLINE,connect)=>result.context("MCP refresh timed out")?.map_err(|_|anyhow!("MCP connection or catalog refresh failed"))?,
        };
        *guard = Some(session);
        Ok(guard)
    }

    async fn search(&self, call: &ToolCall, cancel: &Cancellation) -> Result<Value> {
        let args = &call.args;
        only(args, &["operation", "query", "kind", "server_id", "limit"])?;
        ensure!(args["operation"] == "search", "unknown connector operation");
        let query = optional(args, "query")?.case_fold().collect::<String>();
        let filter = optional(args, "server_id")?;
        let kind = optional(args, "kind")?;
        let limit = match &args["limit"] {
            Value::Null => 100,
            value => value
                .as_u64()
                .filter(|n| (1..=500).contains(n))
                .context("invalid connector search limit")? as usize,
        };
        let servers = self.servers(call, cancel).await?;
        ensure!(
            filter.is_empty() || servers.contains_key(filter),
            "unknown MCP server"
        );
        let mut count = 0;
        let mut found = Vec::new();
        let mut unavailable = Vec::new();
        let mut top = Value::Null;
        for (id, row) in servers {
            if !filter.is_empty() && filter != id {
                continue;
            }
            let guard = match self.session(call, &row, cancel).await {
                Ok(lock) => lock,
                Err(error) if filter.is_empty() && error_code(&error) != "cancelled" => {
                    unavailable.push(id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let session = guard.as_ref().context("MCP session unavailable")?;
            for row in session.rows() {
                if !kind.is_empty() && row["kind"] != kind {
                    continue;
                }
                if !query.is_empty()
                    && !matches(
                        &query,
                        &json!({"name":row["name"],"description":row["descriptor"]["description"]}),
                        &["name", "description"],
                    )
                {
                    continue;
                }
                count += 1;
                if found.len() < limit {
                    let handle = self.handle(call, &row, found.is_empty())?;
                    if found.is_empty() {
                        top = json!({"handle":handle,"schema":compact(&row)})
                    }
                    found.push(handle);
                }
            }
        }
        let mut plugins = Vec::new();
        let mut omitted = 0;
        if let Some((resolve, _)) = &self.plugins {
            for row in self.resolve(resolve, call, cancel).await? {
                if !matches(&query, &row, &["package_id", "name", "description"]) {
                    continue;
                }
                if plugins.len() >= limit {
                    omitted += 1;
                    continue;
                }
                plugins.push(self.plugin_handle(call, &row)?);
            }
        }
        Ok(json!({"mcp":found,"plugins":plugins,"top_match":top,
            "coverage":{"mcp_matches":count,"mcp_omitted":count-found.len(),"mcp_unavailable":unavailable,
                "plugins_complete":omitted==0,"plugins_omitted_at_least":omitted,"bounded":count>limit||omitted>0||!unavailable.is_empty()},
            "guidance":"The best MCP match includes its exact schema. Call schema() before invoking secondary matches."
        }))
    }

    async fn plugin(&self, call: ToolCall, payload: Value, cancel: Cancellation) -> Result<Value> {
        let (resolve, invoke) = self
            .plugins
            .as_ref()
            .context("plugin service unavailable")?;
        let method = required(&call.args, "method")?;
        let args = &call.args["arguments"];
        match method {
            "inspect" => only(args, &[])?,
            "read_resource" => {
                only(args, &["contribution_id", "resource"])?;
                required(args, "contribution_id")?;
                required(args, "resource")?;
            }
            "invoke" => {
                only(
                    args,
                    &[
                        "contribution_id",
                        "arguments",
                        "request_id",
                        "idempotency_key",
                        "deadline_ms",
                        "conclude",
                    ],
                )?;
                required(args, "contribution_id")?;
                optional(args, "request_id")?;
                optional(args, "idempotency_key")?;
                ensure!(
                    args.get("arguments").is_none_or(Value::is_object),
                    "invalid plugin arguments"
                );
                ensure!(
                    args.get("deadline_ms").is_none_or(Value::is_u64),
                    "invalid plugin deadline"
                );
            }
            _ => bail!("unsupported plugin operation"),
        }
        let terminal = boolean(args, "conclude", false)?;
        let authorized = self
            .resolve(resolve, &call, &cancel)
            .await?
            .into_iter()
            .any(|row| {
                row["package_id"] == payload["package_id"]
                    && row["package_digest"] == payload["package_digest"]
            });
        ensure!(authorized, "plugin package grant expired");
        let mut request = args.clone();
        request.as_object_mut().unwrap().remove("conclude");
        request["method"] = json!(method);
        request["package_id"] = payload["package_id"].clone();
        request["package_digest"] = payload["package_digest"].clone();
        let running = invoke(call.clone(), request, cancel.clone());
        tokio::pin!(running);
        let mut result = tokio::select! {
            result=&mut running=>result?,
            _=self.stop(&cancel)=>{
                cancel.cancel();
                running.await?
            }
        };
        transport::redact_value(&mut result, &[])?;
        if terminal {
            conclude(&call, &result, false)?
        }
        Ok(result)
    }

    async fn mcp(&self, call: &ToolCall, lease: Value, cancel: &Cancellation) -> Result<Value> {
        let server_id = required(&lease, "server_id")?;
        let kind = required(&lease, "kind")?;
        let name = required(&lease, "name")?;
        let method = required(&call.args, "method")?;
        let args = &call.args["arguments"];
        let mut request_id = optional(args, "request_id")?;
        if request_id.is_empty() {
            request_id = required(&call.origin, "nested_call_id")?
        }
        let active = match method {
            "schema" => {
                only(args, &[])?;
                None
            }
            "invoke" => {
                only(
                    args,
                    &[
                        "operation",
                        "arguments",
                        "request_id",
                        "raise_on_error",
                        "conclude",
                    ],
                )?;
                Some(self.activate(call, request_id, cancel)?)
            }
            _ => bail!("unsupported MCP operation"),
        };
        let raise = boolean(args, "raise_on_error", true)?;
        let terminal = boolean(args, "conclude", false)?;
        let config = self
            .servers(call, cancel)
            .await?
            .remove(server_id)
            .ok_or_else(stale)?;
        let mut guard = self.session(call, &config, cancel).await?;
        let mut row = guard
            .as_ref()
            .and_then(|s| s.find(kind, name))
            .ok_or_else(stale)?;
        if method == "schema" {
            if row["lease"] != lease {
                let replacement = self.handle(call, &row, true)?;
                row = compact(&row);
                row["refreshed"] = json!(true);
                row["replacement_handle"] = replacement;
            }
            return Ok(row);
        }
        if row["lease"] != lease {
            return Err(stale());
        }
        let (rpc, params) = protocol::invocation(&row, args)?;
        let refreshed = self.servers(call, cancel).await?.remove(server_id);
        if refreshed.as_ref() != Some(&config) {
            if let Some(session) = guard.take() {
                session.close().await
            }
            return Err(stale());
        }
        let key = digest(json!([call.chat_id, server_id, request_id]))?;
        let mut owner = call.owner.clone();
        if let Some(scope) = owner["scope"].as_object_mut() {
            scope.remove("kernel_generation");
        }
        let fingerprint = digest(json!([
            owner,
            call.cwd,
            config,
            kind,
            name,
            lease["schema_digest"],
            rpc,
            params
        ]))?;
        if cancel.is_cancelled() || *self.inner.closed.borrow() {
            return Err(cancelled());
        }
        let mut result =
            if let Some(result) = self.inner.ledger.reserve(key.clone(), fingerprint).await? {
                result
            } else {
                let mut session = guard.take().ok_or_else(stale)?;
                let result = tokio::select! {
                    biased;
                    _=self.stop(cancel)=>None,
                    result=timeout(DEADLINE,session.invoke(rpc,params))=>Some(result)
                };
                match result {
                    Some(Ok(Ok(value))) => {
                        *guard = Some(session);
                        self.inner
                            .ledger
                            .settle(key, value)
                            .await
                            .map_err(|_| uncertain())?
                    }
                    _ => {
                        if !matches!(result, Some(Ok(_))) {
                            session.cancel().await
                        }
                        session.close().await;
                        return Err(if result.is_none() {
                            cancelled()
                        } else {
                            uncertain()
                        });
                    }
                }
            };
        drop(active);
        if raise && result["is_error"] == true {
            return Err(err(
                "mcp_tool_error",
                "The MCP capability reported an error. Use raise_on_error=False to inspect it.",
            ));
        }
        let data = protocol::result_data(&result);
        if let Some(next) = data["next_tool"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut session = guard.take().ok_or_else(stale)?;
            let refreshed = tokio::select! {
                _=self.stop(cancel)=>false,
                answer=timeout(DEADLINE,session.refresh())=>matches!(answer,Ok(Ok(())))
            };
            if refreshed {
                if let Some(row) = session.find("tool", next) {
                    result["next_capability"] =
                        json!({"handle":self.handle(call,&row,true)?,"schema":compact(&row)});
                }
                *guard = Some(session);
            } else {
                result["next_capability_status"] = json!("refresh_failed");
            }
        }
        if terminal {
            conclude(call, &result, true)?
        }
        Ok(result)
    }
}
