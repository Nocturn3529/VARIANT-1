use super::direct::DirectCall;
use super::pool::Endpoint;
use super::*;

pub(super) struct Invocation<'a> {
    pub endpoint: Endpoint<'a>,
    pub config: &'a Value,
    pub lease: &'a Value,
    pub request: &'a str,
    pub owner: Value,
    pub args: &'a Value,
}

enum Receipt<'a> {
    Managed(DirectCall),
    Package(&'a Ledger, String, String),
}

pub(super) fn effectful(rpc: &str) -> bool {
    !matches!(rpc, "resources/read" | "prompts/get")
}

pub(super) fn unresolved(rpc: &str) -> anyhow::Error {
    if effectful(rpc) {
        uncertain()
    } else {
        err("mcp_request_failed", "MCP request did not complete.")
    }
}

impl Receipt<'_> {
    async fn reserve(&self, rpc: &'static str) -> Result<Option<Value>> {
        match self {
            Self::Managed(call) => call.reserve().await,
            Self::Package(ledger, key, fingerprint) => {
                ledger.reserve(key.clone(), fingerprint.clone(), rpc).await
            }
        }
    }

    async fn failed(self) {
        if let Self::Managed(call) = self {
            let _ = call.failed().await;
        }
    }

    async fn settle(self, result: Value) -> Result<Value> {
        match self {
            Self::Managed(call) => call.settle(result).await,
            Self::Package(ledger, key, _) => ledger.settle(key, result).await,
        }
    }
}

impl Connectors {
    async fn record_subscription(&self, invocation: &Invocation<'_>, rpc: &str) -> Result<()> {
        if let Some(generation) = invocation.config["registry_generation"].as_u64() {
            if matches!(rpc, "resources/subscribe" | "resources/unsubscribe") {
                let server = required(invocation.config, "id")?.to_owned();
                let chat = invocation.endpoint.chat.to_owned();
                let uri = required(invocation.lease, "name")?.to_owned();
                let active = rpc == "resources/subscribe";
                let registry = self.registry()?.clone();
                spawn_blocking(move || {
                    registry.subscribe_for(&server, generation, &chat, &uri, active)
                })
                .await??;
            }
        }
        Ok(())
    }

    pub(super) async fn invoke_once(
        &self,
        guard: &mut Option<Session>,
        invocation: Invocation<'_>,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let Invocation {
            ref endpoint,
            config,
            lease,
            request,
            ref owner,
            args,
        } = invocation;
        let server_id = required(config, "id")?;
        let kind = required(lease, "kind")?;
        let name = required(lease, "name")?;
        let current = guard.as_ref().ok_or_else(stale)?;
        let row = current
            .find(kind, name)
            .filter(|r| r["lease"] == *lease)
            .ok_or_else(stale)?;
        let (rpc, params) = protocol::invocation(&row, args)?;
        if matches!(kind, "resource" | "resource_template") {
            crate::mcp_registry::validate_resource(name)?;
        }
        let latest = tokio::select! {
            biased;
            _=current.revoked.cancelled()=>return Err(stale()),
            result=timeout(DEADLINE, self.server_rows(endpoint.chat, cancel))=>
                result.context("MCP inventory timed out")??.remove(server_id),
        };
        if latest.as_ref() != Some(config)
            || self
                .verify_session(endpoint, config, current, cancel)
                .await
                .is_err()
        {
            if let Some(session) = guard.take() {
                session.close().await;
            }
            return Err(stale());
        }
        let receipt = if config.get("registry_generation").is_some() {
            Receipt::Managed(DirectCall::new(
                self.registry()?,
                &invocation,
                rpc,
                &params,
            )?)
        } else {
            let key = digest(json!([endpoint.chat, server_id, request]))?;
            let fingerprint = digest(json!([
                owner,
                endpoint.cwd,
                config,
                kind,
                name,
                lease["schema_digest"],
                rpc,
                params
            ]))?;
            Receipt::Package(&self.inner.ledger, key, fingerprint)
        };
        if cancel.is_cancelled() || current.revoked.is_cancelled() || *self.inner.closed.borrow() {
            return Err(cancelled());
        }
        if let Some(prior) = receipt.reserve(rpc).await? {
            return Ok(prior);
        }
        let mut session = guard.take().ok_or_else(stale)?;
        let revoked = session.revoked.clone();
        let result = tokio::select! {
            biased;
            _=self.stop(cancel)=>None,
            _=revoked.cancelled()=>None,
            answer=timeout(DEADLINE,session.invoke(rpc,params))=>Some(answer)
        };
        match result {
            Some(Ok(Ok(value))) => {
                if self.record_subscription(&invocation, rpc).await.is_err() {
                    session.close().await;
                    receipt.failed().await;
                    return Err(uncertain());
                }
                *guard = Some(session);
                receipt.settle(value).await.map_err(|_| unresolved(rpc))
            }
            other => {
                if !matches!(other, Some(Ok(_))) {
                    session.cancel().await;
                }
                session.close().await;
                receipt.failed().await;
                Err(
                    if !effectful(rpc) && other.is_none() && cancel.is_cancelled() {
                        cancelled()
                    } else {
                        unresolved(rpc)
                    },
                )
            }
        }
    }
}
