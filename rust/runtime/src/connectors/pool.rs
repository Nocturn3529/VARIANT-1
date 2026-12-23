use super::*;
use std::sync::MutexGuard;

#[derive(Clone, Default)]
pub(super) struct Slot {
    pub session: Arc<AsyncMutex<Option<Session>>>,
    pub revoked: Cancellation,
    pub direct: bool,
    pub registration: String,
}

impl Slot {
    fn idle(&self) -> bool {
        Arc::strong_count(&self.session) == 1
    }

    pub(super) async fn close(self) {
        self.revoked.cancel();
        if let Some(session) = self.session.lock().await.take() {
            session.close().await
        }
    }
}

pub(super) struct Endpoint<'a> {
    pub chat: &'a str,
    pub cwd: &'a Path,
    pub scope: Option<Value>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Intent {
    Connect,
    Discover,
    Invoke,
    Refresh,
    Ping,
}

impl Connectors {
    pub(super) fn pool(&self) -> Result<MutexGuard<'_, Pool>> {
        self.inner
            .sessions
            .lock()
            .map_err(|_| anyhow!("MCP session registry unavailable"))
    }

    pub fn with_registry(mut self, registry: McpRegistry) -> Result<Self> {
        let inner =
            Arc::get_mut(&mut self.inner).context("configure MCP before sharing the runtime")?;
        ensure!(
            inner.registry.is_none() && registry.owns(&inner.root),
            "MCP registry does not match this profile"
        );
        inner.registry = Some(registry);
        Ok(self)
    }

    pub fn registry(&self) -> Result<&McpRegistry> {
        self.inner
            .registry
            .as_ref()
            .context("direct MCP management not configured")
    }

    pub(super) fn inventory(&self, chat: &str) -> Result<BTreeMap<String, Value>> {
        let installed = (self.inner.resolve)(chat)?;
        let values = match &self.inner.registry {
            Some(registry) => registry.resolve(chat, installed)?,
            None => installed,
        };
        let mut rows = BTreeMap::new();
        for row in values {
            let id = required(&row, "id")?;
            ensure!(id.len() <= 512, "MCP server identifier too long");
            if let Some(descriptor) = row.get("descriptor") {
                ensure!(
                    row["kind"] == "mcp_server"
                        && descriptor["id"] == id
                        && row.get("registry_generation").is_none(),
                    "invalid MCP server contribution"
                );
                required(&row, "package_digest")?;
            }
            ensure!(
                rows.insert(id.to_owned(), row).is_none(),
                "duplicate MCP server identifier"
            );
        }
        Ok(rows)
    }

    pub(super) async fn server_rows(
        &self,
        chat: &str,
        cancel: &Cancellation,
    ) -> Result<BTreeMap<String, Value>> {
        let observed = self
            .pool()?
            .iter()
            .filter(|((owner, _), _)| owner == chat)
            .map(|(key, slot)| (key.clone(), Arc::downgrade(&slot.session)))
            .collect::<Vec<_>>();
        let service = self.clone();
        let owner = chat.to_owned();
        let mut rows = tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            result=spawn_blocking(move||service.inventory(&owner))=>result?.map_err(|_|anyhow!("connector inventory unavailable"))?
        };
        let registrations = rows
            .iter()
            .map(|(id, row)| Ok((id.clone(), digest(row.clone())?)))
            .collect::<Result<HashMap<_, _>>>()?;
        let retire = {
            let mut pool = self.pool()?;
            let mut retired = Vec::new();
            for (key, previous) in observed {
                if pool.get(&key).is_some_and(|slot| {
                    previous.ptr_eq(&Arc::downgrade(&slot.session))
                        && registrations.get(&key.1) != Some(&slot.registration)
                }) {
                    if let Some(slot) = pool.remove(&key) {
                        slot.revoked.cancel();
                        retired.push(slot);
                    }
                }
            }
            rows.retain(|id, row| {
                row.get("registry_generation").is_none()
                    || pool.get(&(chat.to_owned(), id.clone())).is_some_and(|s| {
                        s.direct
                            && !s.revoked.is_cancelled()
                            && registrations.get(id) == Some(&s.registration)
                    })
            });
            retired
        };
        for slot in retire {
            if slot.idle() {
                slot.close().await;
            }
        }
        Ok(rows)
    }

    pub(super) async fn servers(
        &self,
        call: &ToolCall,
        cancel: &Cancellation,
    ) -> Result<BTreeMap<String, Value>> {
        self.server_rows(&call.chat_id, cancel).await
    }

    async fn materialize(&self, target: &Endpoint<'_>, row: &Value) -> Result<(Value, String)> {
        let chat = target.chat.to_owned();
        let registration = row.get("registry_generation").is_some();
        let scope = if registration {
            None
        } else {
            target.scope.as_ref()
        };
        let (wire, stamp) = if let Some(registry) = self.inner.registry.clone() {
            let row = row.clone();
            spawn_blocking(move || registry.materialize_pinned(&chat, &row)).await??
        } else {
            (row.clone(), digest(row.clone())?)
        };
        let identity = digest(json!([target.chat, target.cwd, scope, stamp]))?;
        Ok((wire, identity))
    }

    pub(super) async fn current_session(
        &self,
        target: &Endpoint<'_>,
        row: &Value,
        session: &Session,
        cancel: &Cancellation,
    ) -> Result<bool> {
        let server = required(row, "id")?;
        let latest = tokio::select! {
            biased;
            _=session.revoked.cancelled()=>return Err(stale()),
            result=timeout(DEADLINE, self.server_rows(target.chat, cancel))=>
                result.context("MCP inventory timed out")??.remove(server),
        };
        if latest.as_ref() != Some(row) {
            return Ok(false);
        }
        Ok(self
            .checked_materialize(target, row, cancel, &session.revoked)
            .await
            .is_ok_and(|(_, authority)| authority == session.authority))
    }

    async fn checked_materialize(
        &self,
        target: &Endpoint<'_>,
        row: &Value,
        cancel: &Cancellation,
        revoked: &Cancellation,
    ) -> Result<(Value, String)> {
        tokio::select! {
            biased;
            _=self.stop(cancel)=>Err(cancelled()),
            _=revoked.cancelled()=>Err(stale()),
            result=timeout(DEADLINE,self.materialize(target,row))=>result.context("MCP credential lookup timed out")?,
        }
    }

    fn select_slot(
        &self,
        key: (String, String),
        direct: bool,
        registration: String,
        intent: Intent,
    ) -> Result<(Slot, Option<Slot>)> {
        let mut pool = self.pool()?;
        if self.detached() {
            return Err(cancelled());
        }
        if let Some(slot) = pool.get(&key) {
            if slot.direct != direct
                || slot.registration != registration
                || slot.revoked.is_cancelled()
            {
                return Err(stale());
            }
            return Ok((slot.clone(), None));
        }
        if (direct && intent != Intent::Connect)
            || !matches!(intent, Intent::Connect | Intent::Discover)
        {
            return Err(stale());
        }
        let prior = if pool.len() >= MAX_SESSIONS {
            let idle = pool
                .iter()
                .find(|(_, v)| !v.direct && v.idle())
                .map(|(k, _)| k.clone())
                .context("MCP session limit reached")?;
            pool.remove(&idle)
        } else {
            None
        };
        let slot = Slot {
            direct,
            registration,
            ..Slot::default()
        };
        pool.insert(key, slot.clone());
        Ok((slot, prior))
    }

    pub(super) async fn acquire(
        &self,
        target: &Endpoint<'_>,
        row: &Value,
        cancel: &Cancellation,
        intent: Intent,
    ) -> Result<OwnedMutexGuard<Option<Session>>> {
        let id = required(row, "id")?;
        let key = (target.chat.to_owned(), id.to_owned());
        let direct = row.get("registry_generation").is_some();
        let (slot, retired) = self.select_slot(key, direct, digest(row.clone())?, intent)?;
        if let Some(old) = retired {
            old.close().await;
        }
        let mut guard = tokio::select! {
            biased;
            _=self.stop(cancel)=>return Err(cancelled()),
            _=slot.revoked.cancelled()=>return Err(stale()),
            guard=slot.session.lock_owned()=>guard,
        };
        let prepared = self
            .checked_materialize(target, row, cancel, &slot.revoked)
            .await;
        if prepared.is_err() {
            if let Some(old) = guard.take() {
                old.close().await;
            }
        }
        let (wire, identity) = prepared?;
        if guard
            .as_ref()
            .is_some_and(|s| s.authority != identity || !s.live())
        {
            if let Some(old) = guard.take() {
                old.close().await;
            }
        }
        if guard.is_none()
            && (direct && intent != Intent::Connect
                || !matches!(intent, Intent::Connect | Intent::Discover))
        {
            return Err(stale());
        }
        if guard.is_none() {
            let open = async {
                let generation = self.inner.ledger.generation().await?;
                if self.detached() || slot.revoked.is_cancelled() || cancel.is_cancelled() {
                    return Err(cancelled());
                }
                Session::open(
                    &wire,
                    target.cwd,
                    identity,
                    generation,
                    slot.revoked.clone(),
                )
                .await
            };
            *guard = Some(tokio::select! {
                biased;
                _=self.stop(cancel)=>return Err(cancelled()),
                _=slot.revoked.cancelled()=>return Err(stale()),
                result=timeout(DEADLINE,open)=>result.context("MCP connection timed out")?.map_err(|_|anyhow!("MCP connection failed"))?,
            });
        }
        let current = guard.as_mut().ok_or_else(stale)?;
        let refresh = async {
            if intent == Intent::Ping {
                current.ping().await?;
            } else {
                current.refresh().await?;
            }
            if direct {
                let publish = async {
                    let registry = self.registry()?.clone();
                    let generation = row["registry_generation"]
                        .as_u64()
                        .context("invalid MCP server generation")?;
                    let revision = current.revision();
                    if intent == Intent::Connect {
                        let lookup = registry.clone();
                        let server = id.to_owned();
                        let chat = target.chat.to_owned();
                        let subscriptions =
                            spawn_blocking(move || lookup.subscriptions_for(&server, &chat))
                                .await??;
                        for uri in subscriptions {
                            if current.find("resource", &uri).is_some() {
                                current.restore_subscription(&uri).await?;
                            }
                        }
                    }
                    let server = id.to_owned();
                    spawn_blocking(move || {
                        registry.update(&server, generation, revision, "connected")
                    })
                    .await??;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                publish?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let result = tokio::select! {
            biased;
            _=self.stop(cancel)=>Err(cancelled()),
            _=slot.revoked.cancelled()=>Err(stale()),
            result=timeout(DEADLINE,refresh)=>match result {
                Ok(Ok(()))=>Ok(()),
                _=>Err(anyhow!("MCP catalog refresh failed or timed out")),
            },
        };
        if let Err(error) = result {
            if let Some(session) = guard.take() {
                session.close().await;
            }
            return Err(error);
        }
        Ok(guard)
    }

    pub(super) async fn session(
        &self,
        call: &ToolCall,
        row: &Value,
        cancel: &Cancellation,
    ) -> Result<OwnedMutexGuard<Option<Session>>> {
        let intent = if call.alias == "connectors" {
            Intent::Discover
        } else {
            Intent::Invoke
        };
        let target = Endpoint::tool(call);
        self.acquire(&target, row, cancel, intent).await
    }
}

impl<'a> Endpoint<'a> {
    pub(super) fn tool(call: &'a ToolCall) -> Self {
        Self {
            chat: &call.chat_id,
            cwd: &call.cwd,
            scope: Some(scope(call)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn delayed_inventory_and_old_callers_cannot_retire_the_new_registration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (entered, started) = tokio::sync::oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let (done, proceed) = std::sync::mpsc::channel();
        let proceed = Mutex::new(proceed);
        let api = Connectors::open(
            temp.path(),
            Arc::new(move |_| {
                let _ = entered.lock().unwrap().take().unwrap().send(());
                proceed
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))?;
                Ok(vec![])
            }),
        )?;
        let key = ("alpha".to_string(), "local".to_string());
        api.select_slot(
            key.clone(),
            true,
            "registration-a".to_owned(),
            Intent::Connect,
        )?;
        let service = api.clone();
        let lookup =
            tokio::spawn(
                async move { service.server_rows("alpha", &Cancellation::default()).await },
            );
        timeout(Duration::from_secs(5), started).await??;
        let old = api.pool()?.remove(&key).unwrap();
        old.close().await;
        let (live, _) = api.select_slot(
            key.clone(),
            true,
            "registration-b".to_owned(),
            Intent::Connect,
        )?;
        done.send(())?;
        assert!(lookup.await??.is_empty());
        assert!(api
            .select_slot(
                key.clone(),
                true,
                "registration-a".to_owned(),
                Intent::Invoke
            )
            .is_err());
        let (after, _) = api.select_slot(key, true, "registration-b".to_owned(), Intent::Ping)?;
        assert!(Arc::ptr_eq(&live.session, &after.session));
        assert!(!live.revoked.is_cancelled());
        api.shutdown().await
    }
}
