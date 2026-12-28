use super::dispatch::Invocation;
use super::pool::{Endpoint, Intent};
use super::*;
use crate::mcp_registry::{spec_digest, RegistrationStamp};

fn operator(chat: &str) -> Value {
    json!({"chat_id":chat,"surface":"websocket"})
}

fn invocation_input(msg: &Value) -> Result<(&str, Value)> {
    let request = optional(msg, "mcp_request_id")?;
    let request = if request.is_empty() {
        required(msg, "request_id")?
    } else {
        request
    };
    let mut args = json!({"operation":msg.get("operation").cloned().unwrap_or(json!("call"))});
    if let Some(input) = msg.get("arguments") {
        args["arguments"] = input.clone();
    }
    Ok((request, args))
}

fn live_status(slot: Option<Slot>, id: &str) -> Value {
    let fallback = json!({"server_id":id,"status":"disconnected"});
    let Some(slot) = slot else {
        return fallback;
    };
    let Ok(guard) = slot.session.try_lock() else {
        return json!({"server_id":id,"status":"busy","in_flight":1});
    };
    guard
        .as_ref()
        .filter(|s| s.live())
        .map(Session::status)
        .unwrap_or(fallback)
}

impl Connectors {
    pub fn cached_catalog(&self, chat: &str) -> Result<Vec<Value>> {
        ensure!(!chat.trim().is_empty(), "MCP catalog requires chat scope");
        self.inner.ledger.open_chat(chat)?;
        let mut sessions = self
            .pool()?
            .iter()
            .filter(|((owner, _), slot)| owner == chat && !slot.revoked.is_cancelled())
            .map(|((_, id), slot)| (id.clone(), slot.clone()))
            .collect::<Vec<_>>();
        if sessions.is_empty() {
            return Ok(vec![]);
        }
        let current = self
            .inventory(chat)
            .map_err(|_| anyhow!("connector inventory unavailable"))?;
        sessions.sort_by(|a, b| a.0.cmp(&b.0));
        let mut bytes = 0;
        let mut rows = Vec::new();
        for (id, slot) in sessions {
            let Some(row) = current.get(&id) else {
                continue;
            };
            if digest(row.clone())? != slot.registration {
                continue;
            }
            let Ok(guard) = slot.session.try_lock() else {
                continue;
            };
            let Some(session) = guard.as_ref().filter(|s| s.live()) else {
                continue;
            };
            for row in session.rows() {
                bytes += serde_json::to_vec(&row)?.len();
                if bytes > MAX_FRAME || rows.len() >= 20_000 {
                    return Ok(rows);
                }
                rows.push(row);
            }
        }
        Ok(rows)
    }

    fn status(&self, chat: &str, id: &str) -> Result<Value> {
        let slot = self.pool()?.get(&(chat.into(), id.into())).cloned();
        if let Some(slot) = &slot {
            let registration = self.inventory(chat)?.remove(id).map(digest).transpose()?;
            if registration.as_ref() != Some(&slot.registration) {
                return Ok(live_status(None, id));
            }
        }
        Ok(live_status(slot, id))
    }

    pub async fn tombstone_chat(&self, chat: &str) -> Result<()> {
        ensure!(
            !chat.is_empty()
                && chat.len() <= 512
                && chat == chat.trim()
                && !chat.chars().any(char::is_control),
            "invalid MCP owner"
        );
        let service = self.clone();
        let chat = chat.to_owned();
        tokio::spawn(async move {
            let marked = service.inner.ledger.retire_chat(chat.clone()).await;
            let disconnected = service.disconnect_chat(&chat).await;
            if let Some(registry) = service.inner.registry.clone() {
                spawn_blocking(move || registry.retire_chat(&chat)).await??;
            }
            marked?;
            disconnected
        })
        .await?
    }

    pub fn configured_for_chat(&self, chat: &str) -> Result<Vec<Value>> {
        let scope = self.scoped(chat)?;
        let mut list = scope.registry()?.configured()?;
        let mut inventory = None;
        for row in &mut list {
            if row["configuration_required"] == true {
                continue;
            }
            let id = required(row, "server_id")?;
            let slot = scope.pool()?.get(&(chat.to_owned(), id.into())).cloned();
            let slot = if let Some(slot) = slot {
                if inventory.is_none() {
                    inventory = Some(scope.inventory(chat)?)
                }
                let current = inventory
                    .as_mut()
                    .and_then(|inv| inv.remove(id))
                    .map(digest)
                    .transpose()?;
                (current.as_ref() == Some(&slot.registration) && !slot.revoked.is_cancelled())
                    .then_some(slot)
            } else {
                None
            };
            let status = live_status(slot, id);
            row.as_object_mut()
                .context("invalid MCP configuration")?
                .extend(status.as_object().unwrap().clone());
        }
        ensure!(!scope.detached(), "MCP status no longer available");
        Ok(list)
    }

    pub async fn disconnect_chat(&self, chat: &str) -> Result<()> {
        ensure!(!chat.trim().is_empty(), "MCP chat required");
        let retired = {
            let mut admissions = self
                .inner
                .admissions
                .lock()
                .map_err(|_| anyhow!("MCP admissions unavailable"))?;
            let mut pool = self.pool()?;
            if let Some(token) = admissions.remove(chat).and_then(|t| t.upgrade()) {
                token.cancel();
            }
            let keys = pool
                .keys()
                .filter(|(owner, _)| owner == chat)
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|k| pool.remove(&k))
                .collect::<Vec<_>>()
        };
        for slot in &retired {
            slot.revoked.cancel();
        }
        for slot in retired {
            slot.close().await;
        }
        Ok(())
    }

    async fn take_direct(&self, chat: &str, id: &str) -> Result<()> {
        let prior = {
            let mut pool = self.pool()?;
            if self.detached() {
                return Err(cancelled());
            }
            ensure!(
                !pool
                    .iter()
                    .any(|((owner, server), slot)| server == id && (owner != chat || !slot.direct)),
                "MCP server belongs to another active scope"
            );
            pool.remove(&(chat.to_owned(), id.to_owned()))
        };
        if let Some(slot) = prior {
            slot.close().await;
        }
        Ok(())
    }

    async fn change_server(
        &self,
        target: &Endpoint<'_>,
        msg: &Value,
        cancel: &Cancellation,
        reviewed: Option<&RegistrationStamp>,
        registered: impl FnOnce(&Value) -> Result<()> + Send,
    ) -> Result<Value> {
        let id = required(msg, "server_id")?.to_owned();
        let action = required(msg, "action")?;
        let chat = target.chat;
        let _single = tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            guard=self.inner.changes.lock()=>guard,
        };
        let registry = self.registry()?.clone();
        let key = id.clone();
        if matches!(action, "disconnect" | "remove") {
            self.take_direct(chat, &id).await?;
            if self.detached() || cancel.is_cancelled() {
                return Err(cancelled());
            }
            if action == "remove" {
                let removed = spawn_blocking(move || registry.remove(&key)).await??;
                return Ok(json!({"server_id":id,"status":"removed","removed":removed}));
            }
            spawn_blocking(move || registry.disconnect(&key, true)).await??;
            return self.status(chat, &id);
        }
        let expected = required(msg, "approved_spec_digest")?.to_owned();
        let spec = msg["spec"].clone();
        let reconnect = action == "reconnect";
        let resolve = self.inner.resolve.clone();
        let owner = chat.to_owned();
        let verify = registry.clone();
        let expected_verify = expected.clone();
        let new_spec = spec.clone();
        let checked = reviewed.cloned();
        let verification = spawn_blocking(move || {
            if let Some(stamp) = checked {
                ensure!(
                    verify.registration_stamp(&key)? == stamp,
                    "MCP registration changed"
                );
            }
            ensure!(
                !resolve(&owner)?.iter().any(|row| row["id"] == key),
                "duplicate MCP server identifier"
            );
            let digest = if reconnect {
                verify.stored_spec_digest(&key)?
            } else {
                spec_digest(&key, &new_spec)?
            };
            ensure!(
                digest == expected_verify,
                "MCP configuration changed since approval"
            );
            Ok::<_, anyhow::Error>(())
        });
        tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            ok=timeout(DEADLINE, verification)=>ok.context("MCP verification timed out")???,
        }
        self.take_direct(chat, &id).await?;
        if self.detached() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        let key = id.clone();
        let registry_copy = registry.clone();
        let stamp = reviewed.cloned();
        let scope = self.clone();
        let token = cancel.clone();
        let row = spawn_blocking(move || {
            if scope.detached() || token.is_cancelled() {
                return Err(cancelled());
            }
            registry_copy.reserve(
                &key,
                (!reconnect).then_some(&spec),
                Some(&expected),
                stamp.as_ref(),
            )
        })
        .await??;
        let generation = row["registry_generation"]
            .as_u64()
            .context("missing MCP registration generation")?;
        let connection = match registered(&row) {
            Ok(()) => self.acquire(target, &row, cancel, Intent::Connect).await,
            Err(error) => Err(error),
        };
        match connection {
            Ok(guard) => Ok(guard.as_ref().context("missing MCP session")?.status()),
            Err(error) => {
                if !self.detached() {
                    self.take_direct(chat, &id).await?;
                }
                let _ = spawn_blocking(move || registry.update(&id, generation, 0, "error")).await;
                Err(error)
            }
        }
    }

    async fn server_control(
        &self,
        target: &Endpoint<'_>,
        msg: &Value,
        cancel: &Cancellation,
        reviewed: Option<&RegistrationStamp>,
        registered: impl FnOnce(&Value) -> Result<()> + Send,
    ) -> Result<Value> {
        let action = required(msg, "action")?;
        if action == "list" {
            let service = self.clone();
            let chat = target.chat.to_owned();
            let list = spawn_blocking(move || service.configured_for_chat(&chat)).await??;
            ensure!(!self.detached(), "MCP status no longer available");
            return Ok(json!(list));
        }
        let id = required(msg, "server_id")?;
        match action {
            "status" => self.status(target.chat, id),
            "connect" | "reconnect" | "disconnect" | "remove" => {
                self.change_server(target, msg, cancel, reviewed, registered)
                    .await
            }
            "refresh" | "ping" => {
                let config = self
                    .server_rows(target.chat, cancel)
                    .await?
                    .remove(id)
                    .ok_or_else(stale)?;
                ensure!(
                    config.get("registry_generation").is_some(),
                    "direct MCP server required"
                );
                let intent = if action == "ping" {
                    Intent::Ping
                } else {
                    Intent::Refresh
                };
                let guard = self.acquire(target, &config, cancel, intent).await?;
                let current = guard.as_ref().ok_or_else(stale)?;
                if action == "ping" {
                    return Ok(json!({"server_id":id,"ok":true}));
                }
                Ok(Value::Array(current.rows().collect()))
            }
            _ => bail!("unsupported MCP server action"),
        }
    }

    /// Check the exact current lease without making a server request or
    /// creating a receipt. A consumed approval may only read an existing result.
    pub fn review_invocation(
        &self,
        chat: &str,
        cwd: &Path,
        msg: &Value,
        receipt_only: bool,
    ) -> Result<Option<Value>> {
        ensure!(
            msg["chat_id"] == chat && !chat.is_empty() && cwd.is_absolute(),
            "invalid MCP review scope"
        );
        self.inner.ledger.open_chat(chat)?;
        let lease = &msg["lease"];
        let id = required(lease, "server_id")?;
        let config = self.inventory(chat)?.remove(id).ok_or_else(stale)?;
        let slot = self
            .pool()?
            .get(&(chat.into(), id.into()))
            .cloned()
            .ok_or_else(stale)?;
        ensure!(
            slot.direct
                && !slot.revoked.is_cancelled()
                && slot.registration == digest(config.clone())?,
            stale()
        );
        let guard = slot.session.try_lock().map_err(|_| stale())?;
        let session = guard.as_ref().filter(|s| s.live()).ok_or_else(stale)?;
        let kind = required(lease, "kind")?;
        let name = required(lease, "name")?;
        let row = session
            .find(kind, name)
            .filter(|r| r["lease"] == *lease)
            .ok_or_else(stale)?;
        let (request, args) = invocation_input(msg)?;
        let (rpc, params) = protocol::invocation(&row, &args)?;
        if matches!(kind, "resource" | "resource_template") {
            crate::mcp_registry::validate_resource(name)?;
        }
        let call = super::direct::DirectCall::new(
            self.registry()?,
            &Invocation {
                endpoint: Endpoint {
                    chat,
                    cwd,
                    scope: None,
                },
                config: &config,
                lease,
                request,
                owner: operator(chat),
                args: &args,
            },
            rpc,
            &params,
        )?;
        if receipt_only {
            return call.receipt().map(Some);
        }
        Ok(None)
    }

    async fn invoke_control(
        &self,
        target: Endpoint<'_>,
        msg: &Value,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let lease = &msg["lease"];
        let id = required(lease, "server_id")?;
        let config = self
            .server_rows(target.chat, cancel)
            .await?
            .remove(id)
            .ok_or_else(stale)?;
        ensure!(
            config.get("registry_generation").is_some(),
            "direct MCP server required"
        );
        let (request, args) = invocation_input(msg)?;
        let mut guard = self
            .acquire(&target, &config, cancel, Intent::Invoke)
            .await?;
        let owner = operator(target.chat);
        self.invoke_once(
            &mut guard,
            Invocation {
                endpoint: target,
                config: &config,
                lease,
                request,
                owner,
                args: &args,
            },
            cancel,
        )
        .await
    }

    pub async fn control(
        &self,
        chat: &str,
        cwd: &Path,
        msg: &Value,
        cancel: &Cancellation,
    ) -> Result<Value> {
        self.control_with_registration(chat, cwd, msg, cancel, None, |_| Ok(()))
            .await
    }

    pub async fn control_with_registration(
        &self,
        chat: &str,
        cwd: &Path,
        msg: &Value,
        cancel: &Cancellation,
        reviewed: Option<&RegistrationStamp>,
        registered: impl FnOnce(&Value) -> Result<()> + Send,
    ) -> Result<Value> {
        ensure!(
            !chat.trim().is_empty() && msg["chat_id"] == chat && cwd.is_absolute() && cwd.is_dir(),
            "invalid MCP control scope"
        );
        ensure!(
            required(msg, "request_id")?.len() <= 512,
            "invalid MCP control request identifier"
        );
        if *self.inner.closed.borrow() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        let target = Endpoint {
            chat,
            cwd,
            scope: None,
        };
        self.scoped(chat)?
            .control_scoped(target, msg, cancel, reviewed, registered)
            .await
    }

    async fn control_scoped(
        &self,
        target: Endpoint<'_>,
        msg: &Value,
        cancel: &Cancellation,
        reviewed: Option<&RegistrationStamp>,
        registered: impl FnOnce(&Value) -> Result<()> + Send,
    ) -> Result<Value> {
        let chat = target.chat;
        let result = match required(msg, "type")? {
            "mcp-v2:server" => {
                self.server_control(&target, msg, cancel, reviewed, registered)
                    .await?
            }
            "mcp-v2:catalog" => {
                let query = optional(msg, "query")?.case_fold().collect::<String>();
                let filter = optional(msg, "server_id")?;
                let kind = optional(msg, "kind")?;
                let limit = msg["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
                let rows=self.cached_catalog(chat)?.into_iter().filter(|row|{
                    (filter.is_empty()||row["server_id"]==filter) && (kind.is_empty()||row["kind"]==kind)
                        && matches(&query,&json!({"name":row["name"],"description":row["descriptor"]["description"]}),&["name","description"])
                }).take(limit).collect();
                Value::Array(rows)
            }
            "mcp-v2:invoke" => self.invoke_control(target, msg, cancel).await?,
            _ => bail!("unsupported MCP operation"),
        };
        ensure!(
            serde_json::to_vec(&result)?.len() <= MAX_FRAME,
            "MCP response too large"
        );
        Ok(result)
    }
}
