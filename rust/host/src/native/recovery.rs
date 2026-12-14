mod policy;
mod traffic;

use super::{
    catalog::{document, Catalog},
    field, send, Native, Peer,
};
use anyhow::{ensure, Context, Result};
pub(super) use policy::Policy;
use policy::{Conflict, Invalid, PROFILES};
use serde_json::{json, Value};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

#[derive(Debug)]
pub(super) struct CoolingDown(u64);

impl fmt::Display for CoolingDown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f,"The selected provider is cooling down. Try again in {} seconds or choose another model.", self.0)
    }
}

impl std::error::Error for CoolingDown {}

pub(super) struct Recovery {
    dir: PathBuf,
    writer: Arc<Mutex<()>>,
    live: RwLock<Arc<Policy>>,
    cooldowns: Mutex<traffic::Cooldowns>,
}

impl Recovery {
    pub(super) fn open(profile: &Path, writer: Arc<Mutex<()>>) -> Result<Self> {
        let dir = profile.canonicalize()?.join("config");
        let settings = document::load(&dir)?;
        let policy = Policy::stored(&settings).or_else(|_| Policy::stored(&Value::Null))?;
        Ok(Self {
            dir,
            writer,
            live: RwLock::new(Arc::new(policy)),
            cooldowns: Mutex::default(),
        })
    }

    pub(super) fn policy(&self) -> Arc<Policy> {
        self.live.read().unwrap().clone()
    }

    fn command(&self, catalog: &Catalog, msg: &Value, save: bool) -> Result<Value> {
        ensure!(
            [
                "scope",
                "chat_id",
                "session_id",
                "account_id",
                "credential_id",
                "api_key"
            ]
            .iter()
            .all(|k| msg.get(*k).is_none()),
            Invalid("Use the supported routing policy fields only.")
        );
        let _guard = self.writer.lock().ok().context("settings busy")?;
        let policy = if save {
            document::update(&self.dir, |settings| Policy::save(catalog, msg, settings))?
        } else {
            Policy::stored(&document::load(&self.dir)?)?
        };
        let result = json!({
            "config":policy.config, "revision":policy.revision, "profiles":PROFILES,
            "capabilities":{
                "automatic_retry":false, "automatic_reroute":false, "manual_offers":true,
                "auxiliary_dispatch":false, "confirmation_required":true
            }
        });
        let mut active = self.live.write().unwrap();
        if active.revision != policy.revision {
            *active = Arc::new(policy);
        }
        Ok(result)
    }
}

fn public_error(error: &anyhow::Error) -> Value {
    let (code, message) = if let Some(problem) = error.downcast_ref::<Invalid>() {
        ("invalid_routing_setting", problem.0.to_string())
    } else if error.is::<Conflict>() {
        ("revision_conflict", Conflict.to_string())
    } else {
        (
            "routing_setting_failed",
            "Routing settings could not be saved. Refresh and try again.".into(),
        )
    };
    json!({"code":code,"message":message})
}

impl Native {
    pub(super) async fn provider_recovery(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let save = field(msg, "type") == "provider-recovery:set";
        let operation = if save { "set" } else { "get" };
        let raw = field(msg, "request_id");
        let request: String = raw.chars().take(512).collect();
        let request = if request.chars().any(char::is_control)
            || variant1_runtime::display::text(&request.clone().into(), 512, false) != request
        {
            String::new()
        } else {
            request
        };
        let mut reply = json!({"type":"provider-recovery:result", "operation":operation,
            "request_id":request,"ok":false});
        if request.is_empty() {
            reply["error"] = public_error(&Invalid("A request ID is required.").into());
        } else if peer.pinned.is_some() {
            reply["error"] = json!({"code":"main_deck_required","message":"Manage provider recovery in the main window."});
        } else {
            let this = self.clone();
            let msg = msg.clone();
            match tokio::task::spawn_blocking(move || {
                this.recovery.command(&this.catalog, &msg, save)
            })
            .await?
            {
                Ok(result) => {
                    reply["ok"] = true.into();
                    reply["result"] = result;
                }
                Err(error) => reply["error"] = public_error(&error),
            }
        }
        send(&peer.out, reply).await
    }
}
