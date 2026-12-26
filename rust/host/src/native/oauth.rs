mod account;
mod owner;

use super::{catalog::Catalog, field, send, Native, Peer};
use account::Original;
use anyhow::{ensure, Context, Result};
use owner::{Owners, Ticket};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use variant1_host::credentials::subscription::{self, Change};

const FAILED: &str = "Could not verify or save this account. Refresh settings and try again.";
const INVALID: &str = "Interactive sign-in is unavailable for this provider or request.";

// Each provider serializes token exchange. A queued caller re-reads the saved
// credential under this lock. A failed or abandoned exchange defers further
// attempts for the same login even if another catalog setting changes.
#[derive(Default)]
struct RefreshGate {
    last: Option<(String, Instant)>,
    failed: u8,
    usable: bool,
}

impl RefreshGate {
    fn ready(&self, principal: &str, now: Instant) -> bool {
        self.last
            .as_ref()
            .is_none_or(|(prior, next)| prior != principal || now >= *next)
    }

    fn begin(&mut self, principal: String, now: Instant) {
        if self
            .last
            .as_ref()
            .is_none_or(|(prior, _)| prior != &principal)
        {
            self.failed = 0;
        }
        self.usable = false;
        self.failed = self.failed.saturating_add(1).min(4);
        self.last = Some((principal, now + self.delay()));
    }

    fn delay(&self) -> Duration {
        Duration::from_secs(15 << self.failed.saturating_sub(1))
    }

    fn finish(&mut self, succeeded: bool, now: Instant) {
        self.usable = succeeded;
        if succeeded {
            self.failed = 0;
        }
        let delay = self.delay();
        if let Some((_, next)) = &mut self.last {
            *next = now + delay;
        }
    }
}

#[derive(Default)]
pub(super) struct OAuth {
    owners: Owners,
    chatgpt: Mutex<RefreshGate>,
}

impl OAuth {
    pub(super) fn new(_packaged: bool) -> Self {
        Self::default()
    }

    fn accepts(&self, request: &Request, msg: &Value) -> bool {
        request.accepts(msg)
    }

    pub(super) fn disconnect(&self, peer: &str) {
        self.owners.end(Some(peer))
    }
    pub(super) fn shutdown(&self) {
        self.owners.end(None)
    }
}

#[derive(Clone)]
struct Request {
    provider: String,
    id: String,
    expected: Option<u64>,
    registration: Option<String>,
    local_only: bool,
}

fn code(v: &str) -> bool {
    (1..=128).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

impl Request {
    fn read(msg: &Value) -> Self {
        let text = |key: &str| {
            let v = field(msg, key);
            if msg[key] == v
                && code(v)
                && ![
                    "key",
                    "api_key",
                    "token",
                    "secret",
                    "refresh_token",
                    "access_token",
                    "code",
                    "verifier",
                ]
                .iter()
                .any(|name| {
                    let value = field(msg, name);
                    !value.is_empty() && v.contains(value)
                })
            {
                v.to_owned()
            } else {
                String::new()
            }
        };
        Self {
            provider: text("provider").to_ascii_lowercase(),
            id: text("request_id"),
            expected: msg["expected_revision"].as_u64(),
            local_only: msg["local_removal_only"] == true,
            registration: msg["registration_id"]
                .as_str()
                .filter(|id| {
                    id.is_empty()
                        || id.len() == 16
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
                .map(str::to_owned),
        }
    }

    fn accepts(&self, msg: &Value) -> bool {
        if !subscription::manages(&self.provider)
            || self.id.is_empty()
            || msg["provider"] != self.provider
            || msg["request_id"] != self.id
        {
            return false;
        }
        let Some(map) = msg.as_object() else {
            return false;
        };
        match field(msg, "type") {
            "cloud:oauth:cancel" => self.provider == subscription::CHATGPT && map.len() == 3,
            "cloud:oauth:disconnect" => {
                self.expected.is_some()
                    && (map.len() == 4
                        || (map.len() == 5
                            && self.provider == subscription::CHATGPT
                            && self.local_only))
            }
            "cloud:oauth:start" => {
                self.provider == subscription::CHATGPT
                    && self.expected.is_some()
                    && msg["open_browser"] == false
                    && self.registration.is_some()
                    && map.len() == 6
            }
            _ => false,
        }
    }

    fn reply(&self, event: &str) -> Value {
        json!({"type":format!("cloud:oauth:{event}"),"provider":self.provider,"request_id":self.id})
    }

    fn error(&self, disconnect: bool, message: &str) -> Value {
        let mut reply = self.reply(if disconnect {
            "disconnect:error"
        } else {
            "error"
        });
        reply["error"] = message.into();
        reply
    }
}

impl Native {
    async fn exchange(
        &self,
        ticket: &Ticket,
        request: &Request,
        original: &Original,
    ) -> Result<Change> {
        ensure!(
            ticket.live()
                && request.provider == subscription::CHATGPT
                && original.permitted(&self.catalog),
            FAILED
        );
        let pending = original
            .open(&self.catalog)?
            .start_chatgpt(
                self.catalog.chatgpt_host_dir(),
                original.previous(),
                request.registration.as_deref().context(FAILED)?,
            )
            .await?;
        let (url, expires) = pending.verification();
        ensure!(
            ticket.live() && original.permitted(&self.catalog) && (1..=300).contains(&expires),
            FAILED
        );
        let mut reply = request.reply("pending");
        reply["verification_url"] = url.into();
        reply["auth_flow"] = "pkce".into();
        reply["expires_in"] = expires.into();
        send(&ticket.out, reply).await?;
        ensure!(ticket.live() && original.current(&self.catalog), FAILED);
        pending
            .complete(|| {
                ticket.live() && !*self.stopping.borrow() && original.permitted(&self.catalog)
            })
            .await
    }

    async fn account_update(
        self: &Arc<Self>,
        request: &Request,
        ticket: Ticket,
        disconnect: bool,
    ) -> Result<()> {
        let host = self.clone();
        let copy = request.clone();
        let original = tokio::task::spawn_blocking(move || {
            Original::request(&host.catalog, &copy, disconnect)
        })
        .await??;
        let mut revocation = None;
        let outcome = if disconnect {
            revocation = original.revocation(&self.catalog, request.local_only)?;
            None
        } else {
            let mut revoked = ticket.cancellation();
            let mut stop = self.stopping.subscribe();
            tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=> return Ok(()),
                _=revoked.wait_for(|v|*v)=>return Ok(()),
                _=ticket.out.closed()=>return Ok(()),
                result=self.exchange(&ticket,request,&original)=>Some(result?)
            }
        };
        let host = self.clone();
        let out = ticket.out.clone();
        let status = tokio::task::spawn_blocking(move || {
            ticket.commit(|| {
                ensure!(!*host.stopping.borrow(), FAILED);
                original.publish(&host.catalog, outcome, false)
            })
        })
        .await??;
        let mut reply = request.reply(if disconnect {
            "disconnected"
        } else {
            "complete"
        });
        reply["status"] = status;
        if disconnect && request.provider == subscription::CHATGPT {
            reply["revoked"] = match revocation {
                Some(attempt) => attempt.revoke().await.is_ok(),
                None => false,
            }
            .into();
        }
        let _ = send(&out, reply).await;
        self.notify_accounts().await;
        Ok(())
    }

    async fn notify_accounts(self: &Arc<Self>) {
        let Ok(config) = self.model_configuration().await else {
            return;
        };
        for listener in self.listeners.lock().unwrap().values() {
            if listener.pinned.is_none() {
                let _ = listener.out.try_send(config.clone());
            }
        }
    }

    pub(super) async fn oauth(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = Request::read(msg);
        let out = &peer.out;
        if peer.pinned.is_some() {
            return send(
                out,
                json!({"type":"error","error":"main_deck_required","request_id":request.id}),
            )
            .await;
        }
        let kind = field(msg, "type");
        if kind == "cloud:oauth:cancel" {
            let mut reply = request.reply("cancelled");
            let cancelled = self
                .oauth
                .accepts(&request, msg)
                .then(|| self.oauth.owners.cancel(&peer.id, &request))
                .flatten();
            reply["cancelled"] = cancelled.is_some().into();
            return send(out, reply).await;
        }
        let disconnect = kind == "cloud:oauth:disconnect";
        if !(disconnect || kind == "cloud:oauth:start")
            || !self.oauth.accepts(&request, msg)
            || self.catalog.credential_path().is_none()
        {
            return send(out, request.error(disconnect, INVALID)).await;
        }
        let Ok(permit) = self.waiters.clone().try_acquire_owned() else {
            return send(out, request.error(disconnect, FAILED)).await;
        };
        // Refuse an overlapping edit while a one-use refresh token is rotating.
        // Once claimed, the ticket itself excludes the next refresh.
        let claim = if request.provider == subscription::CHATGPT {
            self.oauth
                .chatgpt
                .try_lock()
                .ok()
                .context(FAILED)
                .and_then(|_guard| self.oauth.owners.claim(&peer.id, &request, out.clone()))
        } else {
            self.oauth.owners.claim(&peer.id, &request, out.clone())
        };
        let ticket = match claim {
            Ok(Some(ticket)) => ticket,
            Ok(None) if !disconnect => {
                let mut reply = request.reply("busy");
                reply["error"] = "Sign-in is already pending for this provider.".into();
                return send(out, reply).await;
            }
            _ => return send(out, request.error(disconnect, FAILED)).await,
        };
        let host = self.clone();
        let out = out.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = host.account_update(&request, ticket, disconnect).await {
                let reply = if let Some(reason) = error.downcast_ref::<subscription::PlanRequired>()
                {
                    let mut reply = request.error(disconnect, &reason.to_string());
                    reply["code"] = "plan_required".into();
                    reply
                } else {
                    request.error(disconnect, FAILED)
                };
                let _ = send(&out, reply).await;
            }
        });
        Ok(())
    }

    pub(super) async fn refresh_account(
        &self,
        provider: &str,
        epoch: &std::sync::Weak<variant1_host::models::ModelCatalog>,
    ) -> Result<()> {
        if provider != subscription::CHATGPT {
            return Ok(());
        }
        let mut guard = self.oauth.chatgpt.lock().await;
        let Some(original) = Original::for_refresh(&self.catalog, provider)? else {
            return Ok(());
        };
        ensure!(
            self.oauth.owners.idle(provider) && original.current(&self.catalog),
            FAILED
        );
        let principal = original.principal()?;
        if !guard.ready(&principal, Instant::now()) {
            ensure!(guard.usable && original.unexpired(), FAILED);
            return Ok(());
        }
        ensure!(epoch.ptr_eq(&self.catalog.model_generation()), FAILED);
        let account = original.open(&self.catalog)?;
        guard.begin(principal, Instant::now());
        let mut stop = self.stopping.subscribe();
        let result = tokio::select! {
            biased;
            _=stop.wait_for(|v|*v)=>anyhow::bail!(FAILED),
            result=original.refresh(account,&self.catalog,||self.oauth.owners.idle(provider))=>result
        };
        ensure!(
            !*self.stopping.borrow()
                && self.oauth.owners.idle(provider)
                && original.current(&self.catalog),
            FAILED
        );
        // Expiry skew is only for scheduling refresh. A failed rotation
        // never authorizes continued use of the previous access token.
        let published =
            result.and_then(|change| original.publish(&self.catalog, Some(change), true));
        guard.finish(published.is_ok(), Instant::now());
        ensure!(guard.usable, FAILED);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
