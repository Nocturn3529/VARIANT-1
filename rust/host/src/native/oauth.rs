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

    fn finish(&mut self, succeeded: bool, allow_previous: bool, now: Instant) {
        self.usable = succeeded || allow_previous;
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
    pub(super) personal: bool,
    global: Mutex<RefreshGate>,
    china: Mutex<RefreshGate>,
    codex: Mutex<RefreshGate>,
    workspace: Mutex<RefreshGate>,
    google: Mutex<RefreshGate>,
    xai: Mutex<RefreshGate>,
}

impl OAuth {
    pub(super) fn new(packaged: bool) -> Self {
        Self {
            personal: !packaged,
            ..Self::default()
        }
    }

    fn accepts(&self, request: &Request, msg: &Value) -> bool {
        (request.provider != "xai" || self.personal) && request.accepts(msg)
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
    policy: Option<&'static str>,
    fallback: Option<bool>,
    enrollment: Option<subscription::google::Enrollment>,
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
            policy: ["subscription_first", "subscription_only", "try_both"]
                .into_iter()
                .find(|v| msg["expected_policy"] == *v),
            fallback: msg["accept_key_fallback"].as_bool(),
            enrollment: msg["allow_free_enrollment"].as_bool().map(Into::into),
        }
    }

    fn accepts(&self, msg: &Value) -> bool {
        if self.provider == "xai" {
            if self.id.is_empty() || msg["provider"] != "xai" {
                return false;
            }
            let Some(map) = msg.as_object() else {
                return false;
            };
            if msg["type"] == "cloud:oauth:cancel" {
                return map.len() == 3;
            }
            return map.len() == 7
                && self.expected.is_some()
                && self.policy.is_some()
                && msg["personal_use_confirmed"] == true
                && (msg["type"] == "cloud:oauth:start" && msg["open_browser"] == false
                    || msg["type"] == "cloud:oauth:disconnect" && self.fallback.is_some());
        }
        if self.provider == subscription::google::PROVIDER {
            if self.id.is_empty()
                || msg["provider"] != self.provider
                || msg["request_id"] != self.id
            {
                return false;
            }
            let Some(fields) = msg.as_object() else {
                return false;
            };
            if msg["type"] == "cloud:oauth:cancel" {
                return fields.len() == 3;
            }
            return self.expected.is_some()
                && msg["expected_client_id"].is_string()
                && ((msg["type"] == "cloud:oauth:start"
                    && msg["open_browser"] == false
                    && self.enrollment.is_some()
                    && fields.len() == 7)
                    || (msg["type"] == "cloud:oauth:disconnect" && fields.len() == 5));
        }
        if self.provider == subscription::WORKSPACE
            && (msg["provider"] != subscription::WORKSPACE
                || msg["request_id"] != self.id
                || (msg["type"] != "cloud:oauth:cancel" && self.expected.is_none())
                || (msg["type"] == "cloud:oauth:start" && msg["open_browser"] != false))
        {
            return false;
        }
        subscription::supported(&self.provider)
            && !self.id.is_empty()
            && (self.provider != "openai-codex"
                || msg["type"] != "cloud:oauth:start"
                || self.expected.is_some() && msg["open_browser"] == false)
            && msg.as_object().is_some_and(|row| {
                row.keys().all(|k| match k.as_str() {
                    "request_id" | "provider" | "type" => true,
                    "expected_revision" => {
                        self.expected.is_some() && msg["type"] != "cloud:oauth:cancel"
                    }
                    "open_browser" => msg["type"] == "cloud:oauth:start" && msg[k].is_boolean(),
                    _ => false,
                })
            })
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
        ensure!(ticket.live(), FAILED);
        let account = original.open(&self.catalog)?;
        let personal = request.provider == "xai";
        let google = request.provider == subscription::google::PROVIDER;
        let pending = if google {
            ensure!(original.permitted(&self.catalog), FAILED);
            account
                .start_google(
                    self.catalog.google().context(FAILED)?,
                    request.enrollment.clone().context(FAILED)?,
                )
                .await?
        } else if personal {
            ensure!(
                self.oauth.personal && original.permitted(&self.catalog),
                FAILED
            );
            account.start_personal().await?
        } else {
            account.start().await?
        };
        ensure!(ticket.live() && original.current(&self.catalog), FAILED);
        let (url, code, expires) = pending.verification();
        ensure!(expires > 0, FAILED);
        let mut reply = request.reply("pending");
        reply["verification_url"] = url.into();
        if google {
            ensure!(
                code.is_empty()
                    && expires <= 600
                    && original.permitted(&self.catalog)
                    && self.catalog.google().is_some(),
                FAILED
            );
            reply["auth_flow"] = subscription::google::FLOW.into();
        } else if personal {
            ensure!(
                code.is_empty() && expires <= 300 && original.permitted(&self.catalog),
                FAILED
            );
            reply["auth_flow"] = "pkce".into();
        } else {
            reply["user_code"] = code.into();
        }
        reply["expires_in"] = expires.into();
        send(&ticket.out, reply).await?;
        ensure!(ticket.live() && original.current(&self.catalog), FAILED);
        pending
            .poll_checked(|| {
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
            revocation = original.revocation(&self.catalog)?;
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
        if let Some(revocation) = revocation {
            reply["revoked"] = revocation.revoke().await.is_ok().into();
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
            if cancelled == Some(true) {
                reply["may_have_applied"] = true.into();
                reply["error"]="Check Google AI enrollment before trying again. It may already have completed.".into();
            }
            return send(out, reply).await;
        }
        let disconnect = kind == "cloud:oauth:disconnect";
        if !(disconnect || kind == "cloud:oauth:start")
            || !self.oauth.accepts(&request, msg)
            || (request.provider == subscription::google::PROVIDER
                && self
                    .catalog
                    .google()
                    .is_none_or(|g| msg["expected_client_id"] != g.id()))
            || self.catalog.credential_path().is_none()
        {
            return send(out, request.error(disconnect, INVALID)).await;
        }
        let Ok(permit) = self.waiters.clone().try_acquire_owned() else {
            return send(out, request.error(disconnect, FAILED)).await;
        };
        let ticket = match self.oauth.owners.claim(&peer.id, &request, out.clone()) {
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
                let mut reply = request.error(disconnect, FAILED);
                if request.provider == subscription::google::PROVIDER
                    && (request
                        .enrollment
                        .as_ref()
                        .is_some_and(subscription::google::Enrollment::may_have_applied)
                        || error.is::<subscription::google::EnrollmentUnconfirmed>())
                {
                    reply["error"]="Sign-in did not complete. Check the Google AI account before starting another enrollment.".into();
                    reply["may_have_applied"] = true.into();
                }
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
        let gate = match provider {
            "minimax-oauth" => &self.oauth.global,
            "minimax-oauth-cn" => &self.oauth.china,
            "openai-codex" => &self.oauth.codex,
            subscription::WORKSPACE => &self.oauth.workspace,
            subscription::google::PROVIDER => &self.oauth.google,
            "xai" => &self.oauth.xai,
            _ => return Ok(()),
        };
        let mut guard = gate.lock().await;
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
        // A local publication failure can indicate a changed owner. Permit
        // the old token only after a failed exchange on a non-workspace route.
        let allow_previous =
            result.is_err() && !subscription::chat_scoped(provider) && original.unexpired();
        let published =
            result.and_then(|change| original.publish(&self.catalog, Some(change), true));
        guard.finish(published.is_ok(), allow_previous, Instant::now());
        ensure!(guard.usable, FAILED);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
