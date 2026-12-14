mod identity;

use super::{
    config, store, stored, Gateway, Links, Router, Transport, FAILED, ONLINE, STARTING, STOPPING,
};
use crate::gateway::{
    identifier, ingress, text, valid_adapter, Delivery, MessagingCredentials, State,
};
use anyhow::{ensure, Context, Result};
use identity::{proof, Owner};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::atomic::Ordering, time::Duration};
use tokio::{
    sync::{watch, Mutex},
    task::spawn_blocking,
    time::sleep,
};
use variant1_runtime::extensions::{Extensions, PluginWorkers};
use zeroize::Zeroizing;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    adapter: String,
    package_id: String,
    package_digest: String,
    contribution_id: String,
}

impl Grant {
    fn resolve(&self, extensions: &Extensions) -> Result<Value> {
        ensure!(
            valid_adapter(&self.adapter)
                && !matches!(self.adapter.as_str(), "telegram" | "discord")
                && self.package_digest.len() == 64
                && self.package_digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid messaging plugin grant"
        );
        identifier(&self.package_id)?;
        identifier(&self.contribution_id)?;
        let rows = extensions.resolved_contributions("messaging_adapters", "")?;
        let mut found = rows.into_iter().filter(|row| {
            let adapter = row["descriptor"]["adapter_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(text(row, "id"));
            adapter == self.adapter
        });
        let row = found.next().context("messaging plugin unavailable")?;
        ensure!(
            found.next().is_none()
                && row["package_id"] == self.package_id
                && row["package_digest"] == self.package_digest
                && row["id"] == self.contribution_id
                && row["descriptor"]["effect_class"] == "external_effect",
            "messaging plugin identity changed or ambiguous"
        );
        Ok(row)
    }
}

#[derive(Clone, PartialEq)]
struct Settings {
    revision: u64,
    encrypted: [u8; 32],
    config: Value,
}

impl Settings {
    fn load(
        state: &State,
        adapter: &str,
        credentials: &MessagingCredentials,
        reveal: bool,
    ) -> Result<(Self, Value)> {
        let cfg = config::load(&state.config)?;
        let config = config::plugin_config(state, &cfg, adapter)?;
        let (mut args, encrypted) = credentials.plugin_fields(state, adapter, reveal)?;
        let revision = state
            .credential_revisions
            .get(adapter)
            .copied()
            .unwrap_or(0);
        args["config"] = config.clone();
        Ok((
            Self {
                revision,
                encrypted,
                config,
            },
            args,
        ))
    }
}

struct Plugin {
    grant: Grant,
    descriptor: String,
    credentials: MessagingCredentials,
    extensions: Extensions,
    workers: PluginWorkers,
    settings: Settings,
    interval: Duration,
    deadline: u64,
    transport: Transport,
    auth: Zeroizing<[u8; 32]>,
    router: Router,
}

impl Gateway {
    pub async fn start_plugin_links(
        &self,
        router: Router,
        credentials: &MessagingCredentials,
        extensions: &Extensions,
        workers: &PluginWorkers,
        grants: &Value,
    ) -> Result<Links> {
        ensure!(
            grants
                .as_array()
                .is_some_and(|a| (1..=16).contains(&a.len())),
            "invalid messaging plugin grants"
        );
        let grants: Vec<Grant> = serde_json::from_value(grants.clone())
            .ok()
            .context("invalid messaging plugin grant")?;
        let mut adapters = HashSet::new();
        let mut pending = Vec::new();
        for grant in grants {
            ensure!(
                adapters.insert(grant.adapter.clone()),
                "duplicate messaging plugin grant"
            );
            let (credentials, extensions, workers, router) = (
                credentials.clone(),
                extensions.clone(),
                workers.clone(),
                router.clone(),
            );
            let gateway = self.clone();
            let setup = spawn_blocking(move || -> Result<_> {
                let row = grant.resolve(&extensions)?;
                let descriptor = identifier(text(&row, "descriptor_digest"))?.to_owned();
                let interval = row["descriptor"]["poll_interval_s"]
                    .as_f64()
                    .filter(|v| (0.1..=60.).contains(v))
                    .context("invalid messaging plugin interval")?;
                let deadline = row["descriptor"]["deadline_s"]
                    .as_f64()
                    .unwrap_or(55.)
                    .clamp(1., 300.);
                let mut auth = Zeroizing::new([0u8; 32]);
                getrandom::fill(&mut *auth)
                    .map_err(|_| anyhow::anyhow!("transport proof unavailable"))?;
                {
                    let state = gateway
                        .state
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
                    if !config::enabled(&config::load(&state.config)?, &grant.adapter) {
                        return Ok(None);
                    }
                }
                let metadata = json!({
                    "package_id":grant.package_id,"package_digest":grant.package_digest,
                    "contribution_id":grant.contribution_id,"descriptor_digest":descriptor
                });
                let transport = gateway.bind(&grant.adapter, &*auth,Some(metadata))?;
                let settings = {
                    let mut state = gateway
                        .state
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
                    let Ok(owner) = Owner::load(&mut state, &grant) else {
                        super::identity::quarantine(&mut state, &grant.adapter);
                        return Ok(None);
                    };
                    let candidate = Settings::load(&state, &grant.adapter, &credentials, false)
                        .map(|(settings, _)| settings);
                    let Some(settings) = owner.startup_settings(candidate)? else {
                        super::identity::quarantine(&mut state, &grant.adapter);
                        return Ok(None);
                    };
                    let uncertain: bool = state.writer()?.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM messaging_outbox WHERE adapter=? AND status='unknown_effect')",
                        [&grant.adapter], |row| row.get(0)
                    )?;
                    transport.binding.health.uncertain.store(uncertain,Ordering::SeqCst);
                    settings
                };
                transport.binding.health.set(STARTING);
                Ok(Some(Plugin {
                    grant,
                    descriptor,
                    credentials,
                    extensions,
                    workers,
                    settings,
                    interval: Duration::from_secs_f64(interval),
                    deadline: (deadline * 1000.) as u64,
                    transport,
                    auth,
                    router,
                }))
            })
            .await?;
            if let Some(link) = setup? {
                pending.push(link);
            }
        }
        let (stop, _) = watch::channel(false);
        let tasks = pending
            .into_iter()
            .map(|link| tokio::spawn(link.run(stop.subscribe())))
            .collect();
        Ok(Links {
            stop,
            tasks: Mutex::new(tasks),
            slots: self.slots.clone(),
            authority: Mutex::new(None),
        })
    }
}

impl Plugin {
    async fn authorized(&self, reveal: bool, owner: Option<&Owner>) -> Result<Value> {
        let (grant, descriptor, extensions) = (
            self.grant.clone(),
            self.descriptor.clone(),
            self.extensions.clone(),
        );
        spawn_blocking(move || -> Result<()> {
            let row = grant.resolve(&extensions)?;
            ensure!(
                row["descriptor_digest"] == descriptor,
                "messaging plugin descriptor changed"
            );
            Ok(())
        })
        .await??;
        let credentials = self.credentials.clone();
        let expected = owner.cloned();
        let (current, args) = self
            .transport
            .run(move |state, name| {
                if let Some(owner) = expected {
                    ensure!(
                        !owner.principal_id.is_empty()
                            && Owner::load(state, &owner.grant)? == owner,
                        "messaging owner changed"
                    );
                }
                Settings::load(state, name, &credentials, reveal)
            })
            .await?;
        ensure!(
            self.settings == current
                && self.transport.binding.health.phase.load(Ordering::SeqCst) != STOPPING,
            "messaging plugin authorization changed"
        );
        Ok(args)
    }

    async fn invoke(
        &self,
        arguments: Value,
        key: String,
        poll: Option<(&str, &mut watch::Receiver<bool>)>,
    ) -> Result<Value> {
        let mut args = self.authorized(true, None).await?;
        args.as_object_mut()
            .unwrap()
            .extend(arguments.as_object().context("invalid operation")?.clone());
        let grant = &self.grant;
        let request = json!({
            "package_id":grant.package_id,"package_digest":grant.package_digest,
            "contribution_id":grant.contribution_id,"arguments":args,
            "idempotency_key":key,"deadline_ms":self.deadline,
            "request_id":crate::sessions::id("messaging")?,
        });
        let mut context = json!({"surface":"messaging","adapter":grant.adapter,"package_digest":grant.package_digest});
        if let Some((nonce, _)) = &poll {
            context["poll_binding"] = json!(nonce);
        }
        let call = self.workers.invoke_messaging("", &request, &context);
        tokio::pin!(call);
        let receipt = if let Some((_, stop)) = poll {
            ensure!(!*stop.borrow(), "messaging adapter stopping");
            tokio::select! {
                biased;
                receipt = &mut call => receipt,
                _ = stop.changed() => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), call).await;
                    anyhow::bail!("messaging adapter stopping")
                }
            }
        } else {
            call.await
        }
        .ok()
        .context("messaging plugin operation unavailable")?;
        ensure!(
            receipt["schema"] == "variant1.plugin-invocation.v1"
                && receipt["package_id"] == grant.package_id
                && receipt["package_digest"] == grant.package_digest
                && receipt["contribution_id"] == grant.contribution_id
                && receipt["effect_class"] == "external_effect"
                && receipt["status"] == "succeeded"
                && receipt["attempt_count"] == 1
                && receipt["result"].is_object()
                && receipt["result"].get("ok").is_none_or(|v| v == true)
                && receipt["result"]["error"].is_null(),
            "invalid messaging plugin receipt"
        );
        self.authorized(false, None).await?;
        Ok(receipt)
    }

    async fn poll(&self, shutdown: &mut watch::Receiver<bool>) -> Result<(Owner, bool)> {
        let grant = self.grant.clone();
        let settings = self.settings.clone();
        let (owner, binding, resumed) = self
            .transport
            .run(move |state, _| Owner::begin(state, &grant, &settings))
            .await?;
        let mut receipt = self
            .invoke(
                json!({"operation":"poll","cursor":owner.cursor}),
                owner.key(),
                Some((&binding, shutdown)),
            )
            .await?;
        let replay = receipt["replayed"] == true;
        ensure!(!replay || resumed, "unbound messaging poll receipt");
        let result = receipt["result"].take();
        let settings = self.settings.clone();
        let binding = self.transport.binding.clone();
        let stop = shutdown.clone();
        let current = self
            .transport
            .run(move |state, adapter| {
                ensure!(
                    !*stop.borrow()
                        && state
                            .credential_revisions
                            .get(adapter)
                            .copied()
                            .unwrap_or_default()
                            == settings.revision
                        && binding.health.phase.load(Ordering::SeqCst) != STOPPING,
                    "stale messaging plugin poll"
                );
                owner.accept(state, &result, &settings)
            })
            .await?;
        Ok((current, replay))
    }

    async fn send(&self, owner: &Owner, delivery: &Delivery) -> Result<()> {
        let expected = owner.clone();
        let id = delivery.id.clone();
        let reply_to = self
            .transport
            .run(move |state, _| {
                ensure!(
                    Owner::load(state, &expected.grant)? == expected,
                    "messaging owner changed"
                );
                let record =
                    ingress::load(&state.writer()?.db, &id)?.context("missing plugin delivery")?;
                let cfg = config::load(&state.config)?;
                ensure!(
                    config::enabled(&cfg, &id.adapter) && config::allowed(&cfg, &record.payload),
                    "messaging delivery no longer authorized"
                );
                Ok(text(&record.payload, "reply_to").to_owned())
            })
            .await?;
        let id = &delivery.id;
        let hash = Sha256::digest(format!(
            "{}\0{}\0{}\0{}",
            id.adapter, id.conversation_id, id.message_id, delivery.text
        ));
        let receipt = self
            .invoke(
                json!({"operation":"send_text","principal_id":owner.principal_id,
                    "conversation_id":id.conversation_id,"message_id":id.message_id,
                    "reply_to":reply_to,"text":delivery.text
                }),
                format!("messaging:{}:send:{hash:x}", id.adapter),
                None,
            )
            .await?;
        let result = &receipt["result"];
        ensure!(
            result["principal_id"] == owner.principal_id
                && result["conversation_id"] == id.conversation_id
                && result.get("sent").is_none_or(|v| v == true)
                && result
                    .get("request_message_id")
                    .is_none_or(|v| v == &id.message_id),
            "unconfirmed messaging plugin delivery"
        );
        let remote = proof(text(result, "message_id"))?;
        self.transport
            .confirm(&*self.auth, delivery, remote)
            .await?;
        Ok(())
    }

    async fn connect(&self, shutdown: &mut watch::Receiver<bool>) -> Result<()> {
        while !*shutdown.borrow() {
            let (owner, replay) = self.poll(shutdown).await?;
            if !replay {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    result = self.forward(&owner) => result?,
                }
            }
        }
        Ok(())
    }

    async fn forward(&self, owner: &Owner) -> Result<()> {
        self.transport.binding.health.set(ONLINE);
        for id in self.transport.pending(&*self.auth, 32).await? {
            self.authorized(false, Some(owner)).await?;
            self.transport.route(&*self.auth, &id, &self.router).await?;
        }
        for _ in 0..32 {
            self.authorized(false, Some(owner)).await?;
            let Some(delivery) = self.transport.next_delivery(&*self.auth).await? else {
                break;
            };
            if let Err(error) = self.send(owner, &delivery).await {
                self.transport
                    .binding
                    .health
                    .uncertain
                    .store(true, Ordering::SeqCst);
                return Err(error);
            }
        }
        sleep(self.interval).await;
        Ok(())
    }

    async fn monitor(&self) -> Result<()> {
        loop {
            sleep(Duration::from_millis(250)).await;
            self.authorized(false, None).await?;
        }
    }

    async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let health = &self.transport.binding.health;
        let failed = tokio::select! {
            biased;
            _=health.stop.notified()=>false,
            _=self.monitor()=>true,
            result=self.connect(&mut shutdown)=>result.is_err() && !*shutdown.borrow(),
        };
        if failed {
            health.set(FAILED);
            let _ = self
                .transport
                .run(|state, name| {
                    super::identity::quarantine(state, name);
                    Ok(())
                })
                .await;
        }
        health.disable();
    }
}
