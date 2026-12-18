mod contract;
mod discovery;
mod identity;
mod leases;
mod operator;
mod stdio;
#[cfg(test)]
mod tests;

use self::{
    discovery::Publication,
    identity::{identifier, Owner},
    leases::Lease,
};
use super::{failure, field, store::Writer, Failure, PeerService, Snapshot};
use crate::sessions::now;
use anyhow::{ensure, Context, Result};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
pub(super) use operator::Operator;
use rusqlite::TransactionBehavior;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
pub use stdio::run_stdio;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use variant1_kernel_supervisor::bridge::parse_payload;

const MAX_REQUEST: usize = 1024 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;

struct Output(Vec<u8>);

impl std::io::Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_RESPONSE - self.0.len() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct PeerBridge(Arc<Service>);

struct Service {
    peers: PeerService,
    publication: Publication,
    live: Mutex<HashMap<String, Lease>>,
    closed: AtomicBool,
    permits: Arc<Semaphore>,
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"ok":false,"error":{"code":code}}))).into_response()
}

fn unconfirmed() -> Value {
    json!({"ok":false,"error":{"code":"bridge_request_failed","message":"Peer confirmation unavailable","commit_state":"unknown"}})
}

fn invalid() -> Value {
    json!({"ok":false,"error":{"code":"bridge_request_failed","message":"Invalid peer request","commit_state":"not_committed"}})
}

fn failed(err: anyhow::Error) -> Value {
    if let Some(f) = err.downcast_ref::<Failure>() {
        json!({"ok":false,"error":{"code":f.code,"message":f.message,"commit_state":f.commit_state}})
    } else {
        unconfirmed()
    }
}

impl Service {
    fn authorized(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let Some(token) = values
            .next()
            .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
        else {
            return false;
        };
        values.next().is_none()
            && !self.closed.load(Ordering::Acquire)
            && bool::from(self.publication.token.as_bytes().ct_eq(token))
    }

    fn require_active(&self) -> Result<()> {
        ensure!(
            !self.closed.load(Ordering::Acquire) && self.publication.valid(),
            failure("bridge_request_failed", "Peer publication was revoked")
        );
        Ok(())
    }

    fn invoke(&self, payload: Value, busy: &[String]) -> Result<Value> {
        self.require_active()?;
        let id = identifier(&payload["connection_id"])?;
        let epoch = payload["epoch"]
            .as_i64()
            .filter(|v| *v > 0 && *v < i64::MAX)
            .ok_or_else(leases::stale)?;
        let action = payload["operation"].as_str().unwrap_or_default();
        let register = action == "register";
        let disconnect = action == "disconnect";
        if !matches!(action, "register" | "call" | "heartbeat" | "disconnect") {
            return Ok(invalid());
        }
        let mut live = self.live.lock().map_err(|_| leases::stale())?;
        let time = now()?;
        let mut lease = if register {
            ensure!(
                live.values().filter(|v| v.expires > time).count() < leases::LIMIT
                    || live.contains_key(id),
                failure("bridge_busy", "Peer registration limit reached")
            );
            let owner = Owner::from_registration(&payload, &self.publication)?;
            Lease {
                owner,
                epoch,
                expires: time + leases::LEASE,
            }
        } else {
            let current = live
                .get(id)
                .filter(|l| l.epoch == epoch && l.expires > time)
                .ok_or_else(leases::stale)?;
            ensure!(disconnect || current.owner.live(), leases::stale());
            current.clone()
        };
        let mut writer = self.peers.writer.lock().map_err(|_| leases::stale())?;
        if writer.is_none() {
            *writer = Some(Writer::open(&self.peers.database)?);
        }
        let db = &mut writer.as_mut().context("missing peer writer")?.db;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let time = now()?;
        self.require_active()?;
        leases::expire(&tx, time)?;
        lease.expires = time + leases::LEASE;
        let row = if register {
            let cwd = payload["cwd"].as_str().unwrap_or("");
            ensure!(
                cwd.len() <= 8192 && !cwd.as_bytes().contains(&0),
                failure("bridge_request_failed", "Invalid peer directory")
            );
            lease.register(&tx, id, time, cwd)?
        } else if disconnect {
            lease.close(&tx, id, time)?
        } else {
            lease.touch(&tx, id, time)?
        };
        if let Some(error) = row.get("error") {
            tx.commit()?;
            return Ok(json!({"ok":false,"error":error}));
        }
        let (result, created) = if action == "call" {
            let view = Snapshot::new(Some(&tx), &self.peers.sessions, busy)?;
            contract::call(&view, &row, &payload)?
        } else {
            (row, false)
        };
        ensure!(
            disconnect || lease.owner.live() && now()? < lease.expires,
            leases::stale()
        );
        self.require_active()?;
        tx.commit()?;
        live.retain(|_, entry| entry.expires > time);
        if disconnect {
            live.remove(id);
        } else {
            live.insert(id.to_owned(), lease);
        }
        drop(writer);
        drop(live);
        if created {
            self.peers.changed(&result);
        }
        Ok(json!({"ok":true,"result":result}))
    }

    fn retire(&self, shutdown: bool) -> Result<()> {
        let mut live = self.live.lock().map_err(|_| leases::stale())?;
        if live.is_empty() {
            return Ok(());
        }
        let mut writer = self.peers.writer.lock().map_err(|_| leases::stale())?;
        let db = &mut writer.as_mut().context("missing peer writer")?.db;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = now()?;
        leases::expire(&tx, current)?;
        for (id, lease) in live.iter().filter(|_| shutdown) {
            match lease.close(&tx, id, current) {
                Ok(_) => {}
                Err(e)
                    if e.downcast_ref::<Failure>()
                        .is_some_and(|f| f.code == "peer_connection_stale") => {}
                Err(e) => return Err(e),
            }
        }
        tx.commit()?;
        live.retain(|_, entry| !shutdown && entry.expires > current);
        Ok(())
    }

    fn monitor(service: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(service);
        rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                if service.closed.load(Ordering::Acquire) {
                    return;
                }
                let Ok(current) = now() else {
                    continue;
                };
                let due = service
                    .live
                    .try_lock()
                    .is_ok_and(|leases| leases.values().any(|lease| lease.expires <= current));
                if due {
                    let _ = tokio::task::spawn_blocking(move || service.retire(false)).await;
                }
            }
        });
    }
}

impl PeerBridge {
    pub fn publish(
        profile: &Path,
        port: u16,
        peers: PeerService,
        discovery_dir: Option<&Path>,
    ) -> Result<Self> {
        ensure!(
            profile.is_absolute()
                && profile.canonicalize()?.join("data/astb/astb.sqlite3") == peers.database,
            "peer discovery scope mismatch"
        );
        let publication = Publication::new(
            profile,
            discovery_dir.context("peer discovery requires explicit consent")?,
            port,
        )?;
        let service = Arc::new(Service {
            peers,
            publication,
            live: Mutex::default(),
            closed: AtomicBool::new(false),
            permits: Arc::new(Semaphore::new(8)),
        });
        service.peers.bridge.bind(&service)?;
        Service::monitor(&service);
        Ok(Self(service))
    }

    pub async fn handle(&self, request: Request, busy: Vec<String>) -> Response {
        if !self.0.authorized(request.headers()) {
            return error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        let Ok(permit) = self.0.permits.clone().try_acquire_owned() else {
            return error(StatusCode::SERVICE_UNAVAILABLE, "bridge_busy");
        };
        let body = match tokio::time::timeout(
            Duration::from_secs(5),
            to_bytes(request.into_body(), MAX_REQUEST),
        )
        .await
        {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large"),
            Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request_timeout"),
        };
        let service = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let _limit = permit;
            if service.require_active().is_err() {
                return error(StatusCode::UNAUTHORIZED, "unauthorized");
            }
            let value = match parse_payload(&body) {
                Ok(payload) if payload.is_object() => {
                    service.invoke(payload, &busy).unwrap_or_else(failed)
                }
                _ => invalid(),
            };
            let mut output = Output(Vec::new());
            if serde_json::to_writer(&mut output, &value).is_err() {
                return Json(unconfirmed()).into_response();
            }
            ([(header::CONTENT_TYPE, "application/json")], output.0).into_response()
        })
        .await
        .unwrap_or_else(|_| Json(unconfirmed()).into_response())
    }

    pub fn close(&self) {
        if !self.0.closed.swap(true, Ordering::AcqRel) {
            self.0.permits.close();
            self.0.publication.remove();
            if self.0.retire(true).is_err() {
                eprintln!("[peer-bridge] retaining unconfirmed peer leases until expiry");
            }
        }
    }
}

impl Drop for PeerBridge {
    fn drop(&mut self) {
        self.close();
    }
}
