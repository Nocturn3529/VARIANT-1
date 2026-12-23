mod discord;
mod identity;
pub(super) use identity::offline::unassigned;
pub(super) mod live;
mod media;
mod plugins;
mod telegram;
#[cfg(test)]
mod tests;

use super::{config, Delivery, Gateway, Router, Transport};
use crate::sessions::now;
use anyhow::{ensure, Context, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use reqwest::{redirect::Policy, Client, RequestBuilder, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{watch, Mutex, Notify},
    task::{spawn_blocking, JoinHandle},
    time::sleep,
};
use zeroize::Zeroizing;

pub type CredentialResolver = Arc<dyn Fn(&str) -> Result<Option<Zeroizing<String>>> + Send + Sync>;

pub struct Links {
    stop: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    slots: Arc<tokio::sync::Semaphore>,
    authority: Mutex<Option<Arc<()>>>,
}

impl Links {
    pub async fn shutdown(&self) -> Result<()> {
        self.stop.send_replace(true);
        self.authority.lock().await.take();
        let mut tasks = self.tasks.lock().await;
        let mut failed = false;
        while let Some(task) = tasks.last_mut() {
            failed |= task.await.is_err();
            tasks.pop();
        }
        let _drain = self
            .slots
            .clone()
            .acquire_many_owned(super::SLOTS as u32)
            .await?;
        ensure!(!failed, "messaging adapter did not shut down cleanly");
        Ok(())
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

const OFF: u8 = 0;
const STARTING: u8 = 1;
const ONLINE: u8 = 2;
const RETRY: u8 = 3;
const STOPPING: u8 = 4;
const FAILED: u8 = 5;
pub(super) const FAILED_TEXT: &str =
    "Messaging adapter stopped. Check its configuration and credentials.";

#[derive(Default)]
pub(super) struct Health {
    phase: AtomicU8,
    uncertain: AtomicBool,
    stop: Notify,
}

impl Health {
    fn set(&self, phase: u8) {
        let _ = self
            .phase
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                (old != STOPPING).then_some(phase)
            });
    }

    pub(super) fn disable(&self) {
        if self.phase.load(Ordering::SeqCst) != OFF {
            self.phase.store(STOPPING, Ordering::SeqCst);
            self.stop.notify_one();
        }
    }

    pub(super) fn snapshot(&self) -> (bool, bool, &'static str) {
        let phase = self.phase.load(Ordering::SeqCst);
        let error = if self.uncertain.load(Ordering::SeqCst) {
            "A delivery could not be confirmed. It will not be sent again."
        } else if phase == RETRY {
            "Messaging connection interrupted."
        } else if phase == FAILED {
            FAILED_TEXT
        } else {
            ""
        };
        (
            matches!(phase, STARTING | ONLINE | RETRY),
            phase == ONLINE,
            error,
        )
    }
}

#[derive(Clone, Copy)]
enum Endpoints {
    Provider,
    #[cfg(test)]
    Offline,
    #[cfg(test)]
    Loopback(std::net::SocketAddr, std::net::SocketAddr),
}

impl Endpoints {
    fn http(self, provider: &str) -> String {
        match self {
            Self::Provider => provider.to_owned(),
            #[cfg(test)]
            Self::Offline => panic!("unexpected messaging request"),
            #[cfg(test)]
            Self::Loopback(http, _) => {
                assert!(http.ip().is_loopback());
                format!("http://{http}")
            }
        }
    }

    fn websocket(self, provider: &str) -> String {
        match self {
            Self::Provider => provider.to_owned(),
            #[cfg(test)]
            Self::Offline => panic!("unexpected messaging connection"),
            #[cfg(test)]
            Self::Loopback(_, ws) => {
                assert!(ws.ip().is_loopback());
                format!("ws://{ws}")
            }
        }
    }
}

fn client(endpoints: Endpoints) -> Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .https_only(matches!(endpoints, Endpoints::Provider))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| anyhow::anyhow!("messaging client setup unavailable"))
}

struct Link {
    endpoints: Endpoints,
    client: Client,
    credential: Zeroizing<String>,
    transport: Transport,
    proof: Zeroizing<[u8; 32]>,
    router: Router,
}

impl Gateway {
    pub fn active_adapter_count(&self) -> Option<usize> {
        let state = self.state.try_lock().ok()?;
        let active = state
            .transports
            .values()
            .filter_map(std::sync::Weak::upgrade)
            .filter(|binding| {
                matches!(
                    binding.health.phase.load(Ordering::SeqCst),
                    STARTING | ONLINE | RETRY | STOPPING
                )
            })
            .count();
        Some(active)
    }

    pub async fn start_links(&self, router: Router, resolve: CredentialResolver) -> Result<Links> {
        self.start_with(router, resolve, Endpoints::Provider).await
    }

    async fn start_with(
        &self,
        router: Router,
        resolve: CredentialResolver,
        endpoints: Endpoints,
    ) -> Result<Links> {
        let enabled = self
            .run(|s| {
                let cfg = config::load(&s.config)?;
                Ok(["telegram", "discord"]
                    .into_iter()
                    .filter(|a| config::enabled(&cfg, a))
                    .collect::<Vec<_>>())
            })
            .await?;
        let mut pending = Vec::new();
        for name in enabled {
            let revision = self
                .run(move |s| {
                    if !config::enabled(&config::load(&s.config)?, name) {
                        return Ok(None);
                    }
                    Ok(Some(
                        s.credential_revisions
                            .get(name)
                            .copied()
                            .unwrap_or_default(),
                    ))
                })
                .await?;
            let Some(revision) = revision else { continue };
            let gateway = self.clone();
            let resolver = resolve.clone();
            let resolved = spawn_blocking(move || -> Result<_> {
                let Some(token) = resolver(name)? else {
                    return Ok(None);
                };
                ensure!(
                    (1..=4096).contains(&token.len())
                        && token
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
                    "invalid credential"
                );
                let mut proof = Zeroizing::new([0u8; 32]);
                getrandom::fill(&mut *proof)
                    .map_err(|_| anyhow::anyhow!("transport proof unavailable"))?;
                let transport = gateway.transport(name, &*proof)?;
                let owner = if name == "telegram" {
                    let mut state = gateway
                        .state
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
                    match identity::expected_bot(&mut state) {
                        Ok(id) => id,
                        Err(_) => {
                            identity::quarantine(&mut state, name);
                            return Ok(None);
                        }
                    }
                } else {
                    None
                };
                transport.binding.health.set(STARTING);
                Ok(Some((token, transport, proof, owner)))
            })
            .await
            .ok()
            .and_then(Result::ok)
            .context("messaging adapter setup unavailable")?;
            if let Some((credential, transport, proof, owner)) = resolved {
                let current = self
                    .run(move |s| {
                        Ok(s.credential_revisions
                            .get(name)
                            .copied()
                            .unwrap_or_default())
                    })
                    .await?;
                if revision != current || !transport.enabled(&*proof).await? {
                    continue;
                }
                let client = client(endpoints)?;
                pending.push((
                    Link {
                        endpoints,
                        client,
                        credential,
                        transport,
                        proof,
                        router: router.clone(),
                    },
                    owner,
                ));
            }
        }
        let authority = Arc::new(());
        let marker = Arc::downgrade(&authority);
        self.run(move |s| {
            s.links.retain(|m| m.strong_count() > 0);
            s.links.push(marker);
            Ok(())
        })
        .await?;
        let (stop, _) = watch::channel(false);
        let tasks = pending
            .into_iter()
            .map(|(link, owner)| tokio::spawn(link.run(stop.subscribe(), owner)))
            .collect();
        Ok(Links {
            stop,
            tasks: Mutex::new(tasks),
            slots: self.slots.clone(),
            authority: Mutex::new(Some(authority)),
        })
    }
}

fn stored(db: &Connection, adapter: &str, key: &str) -> Result<Value> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value_json FROM messaging_adapter_state WHERE adapter=? AND key=?",
            params![adapter, key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = raw {
        ensure!(raw.len() <= 65536, "invalid messaging state");
        return Ok(serde_json::from_str(&raw)?);
    }
    Ok(Value::Null)
}

fn store(db: &Connection, adapter: &str, key: &str, value: &Value) -> Result<()> {
    db.execute("INSERT INTO messaging_adapter_state(adapter,key,value_json,updated_at) VALUES(?,?,?,?)
        ON CONFLICT(adapter,key) DO UPDATE SET value_json=excluded.value_json,updated_at=excluded.updated_at",
        params![adapter,key,serde_json::to_string(value)?,now()?])?;
    Ok(())
}

async fn request(req: RequestBuilder) -> Result<(StatusCode, Value)> {
    let mut response = req.send().await.ok().context("messaging request failed")?;
    let code = response.status();
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .ok()
        .context("messaging response interrupted")?
    {
        ensure!(
            data.len() + chunk.len() <= 8 << 20,
            "messaging response too large"
        );
        data.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&data)
        .ok()
        .context("invalid messaging response")?;
    Ok((code, body))
}

enum SendResult {
    Accepted(String),
    Throttled(Duration),
}

fn delay(value: &Value) -> Result<SendResult> {
    let seconds = value
        .as_f64()
        .filter(|s| s.is_finite() && (0.0..=86400.).contains(s))
        .context("invalid messaging retry")?;
    Ok(SendResult::Throttled(Duration::from_secs_f64(
        seconds.max(1.0),
    )))
}

impl Link {
    fn telegram(&self) -> bool {
        self.transport.binding.adapter == "telegram"
    }
    fn health(&self) -> &Health {
        &self.transport.binding.health
    }

    async fn run(self, mut shutdown: watch::Receiver<bool>, owner: Option<String>) {
        tokio::select! {
            biased;
            _=shutdown.changed()=>(),
            _=self.health().stop.notified()=>(),
            _=self.disabled()=>(),
            _=self.connect(owner)=>{
                self.health().set(FAILED);
                let _=self.transport.run(|s,adapter|{
                    identity::quarantine(s,adapter);
                    Ok(())
                }).await;
            },
        }
        self.health().disable();
    }

    async fn settings(&self) -> Result<Value> {
        ensure!(
            self.health().phase.load(Ordering::SeqCst) != STOPPING,
            "adapter stopped"
        );
        self.transport
            .run(|s, adapter| {
                let mut cfg = config::load(&s.config)?;
                ensure!(config::enabled(&cfg, adapter), "adapter disabled");
                Ok(cfg["adapters"][adapter].take())
            })
            .await
    }

    async fn disabled(&self) {
        while self.settings().await.is_ok() {
            sleep(Duration::from_millis(250)).await;
        }
    }

    async fn connect(&self, owner: Option<String>) -> Result<()> {
        let cfg = self.settings().await?;
        if self.transport.binding.approval.is_some() {
            let binding = self.transport.binding.clone();
            self.transport
                .run(move |s, _| {
                    binding
                        .approval
                        .as_ref()
                        .context("Messaging review missing.")?
                        .before_contact(s)
                })
                .await?;
        }
        let bot = if self.telegram() {
            telegram::authenticate(self).await?
        } else {
            discord::authenticate(self).await?
        };
        let id = bot.clone();
        let binding = self.transport.binding.clone();
        self.transport
            .run(move |state, adapter| {
                ensure!(
                    binding.health.phase.load(Ordering::SeqCst) != STOPPING,
                    "adapter stopped"
                );
                if let Some(permit) = &binding.approval {
                    return permit.verify(state, &id);
                }
                if adapter == "telegram" {
                    return identity::pin_bot(state, owner, &id);
                }
                state.writer()?.write(|db| {
                    let previous = stored(db, adapter, "bot_user_id")?;
                    ensure!(
                        previous.is_null() || previous == "" || previous == id,
                        "different messaging principal"
                    );
                    store(db, adapter, "bot_user_id", &json!(id))
                })
            })
            .await?;
        tokio::select! {
            result=self.inbound(&cfg,&bot)=>result,
            result=self.route(&bot)=>result,
            result=self.deliver(&bot)=>result,
        }
    }

    async fn inbound(&self, cfg: &Value, bot: &str) -> Result<()> {
        if self.telegram() {
            self.health().set(ONLINE);
        }
        loop {
            let status = if self.telegram() {
                telegram::poll(self, cfg, bot).await
            } else {
                discord::session(self, cfg, bot).await
            };
            ensure!(
                self.health().phase.load(Ordering::SeqCst) != FAILED,
                "messaging provider authorization rejected"
            );
            if status.is_err() {
                self.health().set(RETRY);
            } else {
                self.health().set(STARTING);
            }
            sleep(Duration::from_millis(if cfg!(test) { 60 } else { 5000 })).await;
            self.settings().await?;
        }
    }

    async fn route(&self, bot: &str) -> Result<()> {
        let mut pending = FuturesUnordered::new();
        let mut running = HashSet::new();
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _=tick.tick(), if pending.len()<8=>{
                    if self.health().phase.load(Ordering::SeqCst)!=ONLINE {continue;}
                    for id in self.transport.pending(&*self.proof,32).await?{
                        self.check_bot(bot).await?;
                        let key=id.conversation_id.clone();
                        if running.insert(key.clone()) {
                            pending.push(async move{
                                let outcome=self.transport.route(&*self.proof,&id,&self.router).await;
                                (key,outcome)
                            });
                        }
                        if pending.len()>=8{break;}
                    }
                }
                Some((key,result))=pending.next(), if !pending.is_empty()=>{
                    running.remove(&key);
                    if result.is_err(){
                        self.transport.run(|state,_|{state.increment("errors");Ok(())}).await?;
                    }
                }
            }
        }
    }

    async fn deliver(&self, bot: &str) -> Result<()> {
        loop {
            if self.health().phase.load(Ordering::SeqCst) != ONLINE {
                sleep(Duration::from_millis(200)).await;
                continue;
            }
            self.check_bot(bot).await?;
            let Some(delivery) = self.transport.next_delivery(&*self.proof).await? else {
                sleep(Duration::from_millis(200)).await;
                continue;
            };
            if self.health().phase.load(Ordering::SeqCst) == STOPPING {
                self.transport
                    .release_unsent(&*self.proof, &delivery)
                    .await?;
                return Ok(());
            }
            let result = if self.telegram() {
                self.check_bot(bot).await?;
                telegram::send(self, &delivery, bot).await
            } else {
                discord::send(self, &delivery, bot).await
            };
            let confirmed = match result {
                Ok(SendResult::Accepted(id)) => self
                    .transport
                    .confirm(&*self.proof, &delivery, &id)
                    .await
                    .is_ok(),
                Ok(SendResult::Throttled(wait)) => {
                    self.transport
                        .defer_unsent(&*self.proof, &delivery, wait.as_secs_f64())
                        .await?;
                    sleep(wait).await;
                    continue;
                }
                Err(_) => false,
            };
            if !confirmed {
                self.health().uncertain.store(true, Ordering::SeqCst);
                self.transport
                    .run(|state, _| {
                        state.increment("errors");
                        Ok(())
                    })
                    .await?;
            }
        }
    }
}
