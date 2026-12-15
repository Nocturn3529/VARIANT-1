mod config;
mod credentials;
mod delivery;
mod ingress;
mod links;
mod media;
mod route;
mod store;

pub use config::review::PairingReview;
pub use credentials::{MessagingCredentials, OperatorCredentials};
pub use delivery::{Delivery, Receipt};
pub use ingress::{Admission, MessageId, RouteKey};
pub use links::live::{ConnectionReview, Connections};
pub use links::{CredentialResolver, Links};
pub use media::Attachments;
pub use route::{Router, Ticket, Turn};
pub use store::migrate_schema;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, task::spawn_blocking};

const SLOTS: usize = 20;

pub(crate) fn bound_sessions(profile: &Path) -> Result<Vec<String>> {
    let settings = config::load(&profile.join("config/messaging.json"))?;
    settings["sessions"]
        .as_object()
        .context("invalid messaging session bindings")?
        .values()
        .map(|session| {
            session
                .as_str()
                .map(str::to_owned)
                .context("invalid messaging session")
        })
        .collect()
}

#[derive(Clone)]
pub struct Gateway {
    state: Arc<Mutex<State>>,
    slots: Arc<Semaphore>,
}

struct State {
    config: PathBuf,
    catalog: Vec<Value>,
    stats: Value,
    failed: HashSet<String>,
    pending: tokio::sync::watch::Sender<bool>,
    credentials: Option<OperatorCredentials>,
    credential_revisions: HashMap<String, u64>,
    policy_revision: u64,
    links: Vec<Weak<()>>,
    transports: HashMap<String, Weak<Binding>>,
    lanes: HashMap<String, Weak<tokio::sync::Mutex<()>>>,
    writer: Option<store::Writer>,
}

struct Binding {
    adapter: String,
    digest: [u8; 32],
    issuer: String,
    health: links::Health,
    plugin: Option<Value>,
    approval: Option<links::live::Permit>,
}

#[derive(Clone)]
pub struct Transport {
    gateway: Gateway,
    binding: Arc<Binding>,
}

fn valid_adapter(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}

fn identifier(value: &str) -> Result<&str> {
    ensure!(
        !value.is_empty()
            && value.trim() == value
            && value.len() <= 512
            && !value.chars().any(char::is_control),
        "invalid messaging identity"
    );
    Ok(value)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

impl State {
    fn increment(&mut self, key: &str) {
        self.stats[key] = self.stats[key]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(1)
            .into();
    }

    fn writer(&mut self) -> Result<&mut store::Writer> {
        self.writer
            .as_mut()
            .context("messaging transport is not registered")
    }
}

impl Gateway {
    pub fn open(profile: impl AsRef<Path>) -> Result<Self> {
        let root = profile.as_ref().canonicalize()?;
        let config = root.join("config/messaging.json");
        let state = State {
            config,
            catalog: serde_json::from_str(include_str!("gateway/catalog.json"))?,
            stats: json!({"received":0,"replied":0,"rejected":0,"duplicates":0,"errors":0}),
            transports: HashMap::new(),
            failed: HashSet::new(),
            pending: tokio::sync::watch::channel(false).0,
            credentials: None,
            credential_revisions: HashMap::new(),
            policy_revision: 0,
            links: Vec::new(),
            lanes: HashMap::new(),
            writer: None,
        };
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            slots: Arc::new(Semaphore::new(SLOTS)),
        })
    }

    async fn run<T: Send + 'static>(
        &self,
        callback: impl FnOnce(&mut State) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self.slots.clone().acquire_owned().await?;
        let shared = self.state.clone();
        spawn_blocking(move || {
            let _slot = slot;
            let mut state = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
            callback(&mut state)
        })
        .await?
    }

    pub fn pairing_updates(&self) -> Result<tokio::sync::watch::Receiver<bool>> {
        Ok(self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("gateway unavailable"))?
            .pending
            .subscribe())
    }

    pub fn transport(&self, adapter: &str, key: &[u8]) -> Result<Transport> {
        self.bind(adapter, key, None)
    }

    fn bind(&self, adapter: &str, key: &[u8], plugin: Option<Value>) -> Result<Transport> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
        self.bind_locked(&mut state, adapter, key, plugin, None)
    }

    fn bind_locked(
        &self,
        state: &mut State,
        adapter: &str,
        key: &[u8],
        plugin: Option<Value>,
        approval: Option<links::live::Permit>,
    ) -> Result<Transport> {
        ensure!(
            valid_adapter(adapter) && (32..=4096).contains(&key.len()),
            "invalid messaging transport"
        );
        state.transports.retain(|_, weak| weak.strong_count() > 0);
        ensure!(
            !state.transports.contains_key(adapter),
            "adapter already registered"
        );
        config::load(&state.config)?;
        if state.writer.is_none() {
            state.writer = Some(store::Writer::open(
                &state.config.with_extension("sqlite3"),
            )?);
        }
        let binding = Arc::new(Binding {
            adapter: adapter.to_owned(),
            digest: Sha256::digest(key).into(),
            issuer: crate::sessions::id("binding")?,
            health: links::Health::default(),
            approval,
            plugin,
        });
        state.failed.remove(adapter);
        state
            .transports
            .insert(adapter.to_owned(), Arc::downgrade(&binding));
        Ok(Transport {
            gateway: self.clone(),
            binding,
        })
    }

    pub async fn handle(&self, msg: &Value, detached: bool) -> Option<Vec<Value>> {
        let kind = text(msg, "type");
        if !kind.starts_with("messaging:") {
            return None;
        }
        let reject = |reason: &str| vec![json!({"type":"messaging:error","error":reason})];
        if detached {
            return Some(reject("Messaging settings require the main window."));
        }
        if matches!(
            kind,
            "messaging:credential:set" | "messaging:credential:clear"
        ) {
            let change = credentials::Change::parse(msg);
            return Some(
                self.run(move |state| Ok(change.apply(state)))
                    .await
                    .unwrap_or_else(|_| reject(credentials::UNAVAILABLE)),
            );
        }
        let request = msg.clone();
        Some(
            self.run(move |state| config::handle(state, &request))
                .await
                .unwrap_or_else(|_| reject("Messaging settings are unavailable.")),
        )
    }
}

impl Transport {
    pub async fn enabled(&self, proof: &[u8]) -> Result<bool> {
        self.authenticate(proof)?;
        self.run(|state, adapter| Ok(config::enabled(&config::load(&state.config)?, adapter)))
            .await
    }

    fn authenticate(&self, proof: &[u8]) -> Result<()> {
        ensure!(
            (32..=4096).contains(&proof.len())
                && bool::from(self.binding.digest.ct_eq(&Sha256::digest(proof))),
            "messaging authentication failed"
        );
        Ok(())
    }

    fn owns(&self, proof: &[u8], id: &MessageId) -> Result<()> {
        self.authenticate(proof)?;
        ensure!(
            id.adapter == self.binding.adapter,
            "messaging transport mismatch"
        );
        id.validate()
    }

    async fn run<T: Send + 'static>(
        &self,
        callback: impl FnOnce(&mut State, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let binding = self.binding.clone();
        self.gateway
            .run(move |state| {
                if let Some(permit) = &binding.approval {
                    if permit.check(state).is_err() {
                        binding.health.disable();
                        anyhow::bail!("Messaging review expired.");
                    }
                }
                callback(state, &binding.adapter)
            })
            .await
    }
}

#[cfg(test)]
mod bindings {
    use super::*;
    use std::fs;

    #[test]
    fn disabled_and_legacy_bindings_are_guarded_without_creating_a_store() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = root.path().join("config");
        assert!(bound_sessions(root.path())?.is_empty());
        assert!(!config.exists());
        fs::create_dir(&config)?;
        let path = config.join("messaging.json");
        let body = json!({
            "enabled":false,
            "sessions":{"telegram:-1:topic:7":"legacy","discord:123":"chat","plugin:space:room":"collection"}
        }).to_string();
        fs::write(&path, &body)?;
        let mut ids = bound_sessions(root.path())?;
        ids.sort();
        assert_eq!(ids, ["chat", "collection", "legacy"]);
        assert_eq!(fs::read_to_string(&path)?, body);
        assert_eq!(fs::read_dir(config)?.count(), 1);
        Ok(())
    }

    #[test]
    fn malformed_binding_records_refuse_deletion_checks_without_repair() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = root.path().join("config");
        fs::create_dir(&config)?;
        let path = config.join("messaging.json");
        for body in [
            "{",
            r#"{"sessions":[]}"#,
            r#"{"sessions":{"telegram:1":null}}"#,
            r#"{"sessions":{"telegram:1":23}}"#,
            r#"{"sessions":{"telegram:1":" padded "}}"#,
            r#"{"sessions":{"telegram:1":"user\nchat"}}"#,
            r#"{"enabled":"yes","sessions":{"telegram:1":"kept"}}"#,
        ] {
            fs::write(&path, body)?;
            assert!(bound_sessions(root.path()).is_err());
            assert_eq!(fs::read_to_string(&path)?, body);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_gateway_settings_are_never_read_as_no_bindings() -> Result<()> {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir()?;
        let config = root.path().join("config");
        fs::create_dir(&config)?;
        let other = root.path().join("foreign.json");
        fs::write(&other, "{}")?;
        symlink(other, config.join("messaging.json"))?;
        assert!(bound_sessions(root.path()).is_err());
        Ok(())
    }
}
