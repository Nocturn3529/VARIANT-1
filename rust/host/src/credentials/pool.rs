use super::{
    service_key, valid_name, CredentialError, CredentialSource, CredentialStore, Destination,
    Lease, Result,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const INVALID: CredentialError = CredentialError::InvalidSettings;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Strategy {
    #[default]
    Priority,
    RoundRobin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolSummary {
    pub stored: usize,
    pub enabled: usize,
    pub eligible: usize,
    pub strategy: Strategy,
    pub revision: u64,
}

struct Entry {
    id: String,
    token: Zeroizing<String>,
    destination: Option<Destination>,
    source: CredentialSource,
    enabled: bool,
    priority: i64,
    cooldown_until: u64,
    expires_at: Option<u64>,
    identity: Arc<()>,
}

fn timestamp(row: &Value, key: &str) -> Result<f64> {
    let Some(value) = row.get(key) else {
        return Ok(0.0);
    };
    let value = value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or(INVALID)?;
    Ok(value)
}

fn destination(row: &Value) -> Result<Option<Destination>> {
    match row.get("base_url") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Destination::new(s).map(Some),
        _ => Err(INVALID),
    }
}

impl Entry {
    fn read(row: &Value, token: &str, legacy: bool) -> Result<Self> {
        let id = if legacy {
            "legacy-primary"
        } else {
            row["id"].as_str().ok_or(INVALID)?
        };
        if !valid_name(id) || token.len() > 524_288 {
            return Err(INVALID);
        }
        let enabled = match row.get("enabled") {
            Some(value) => value.as_bool().ok_or(INVALID)?,
            None => true,
        };
        let priority = match row.get("priority") {
            Some(value) => value.as_i64().ok_or(INVALID)?,
            None if legacy => -1000,
            None => 0,
        };
        let (expires_at, cooldown_until) = CredentialPools::validity(row)?;
        Ok(Self {
            id: id.to_owned(),
            token: Zeroizing::new(token.to_owned()),
            destination: destination(row)?,
            source: if legacy {
                CredentialSource::Legacy
            } else {
                CredentialSource::Pool
            },
            enabled,
            priority,
            cooldown_until,
            expires_at,
            identity: Arc::new(()),
        })
    }

    // Process-only scope. Neither the plaintext key nor this digest belongs in a
    // request, session identity, log, or usage receipt. Rotating a slot breaks the tie.
    fn cooldown_slot(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"variant1.credential.slot.v1\0");
        digest.update(self.id.as_bytes());
        digest.update([0]);
        digest.update(self.token.as_bytes());
        digest.finalize().into()
    }

    fn eligible(&self, now: u64) -> bool {
        self.enabled && self.cooldown_until <= now && self.expires_at.is_none_or(|end| now < end)
    }
}

#[derive(Default)]
struct Pool {
    records: Vec<Entry>,
    base: Option<Destination>,
    strategy: Strategy,
    cursor: usize,
    revision: u64,
}

impl Pool {
    fn read(cloud: &Value, provider: &str) -> Result<Self> {
        let mut records = Vec::new();
        let mut seen = HashSet::new();
        let rows = &cloud["credential_pools"][provider];
        if !rows.is_null() {
            for row in rows.as_array().ok_or(INVALID)? {
                if !row.is_object() {
                    return Err(INVALID);
                }
                let Some(token) = row.get("secret") else {
                    continue;
                };
                let token = token.as_str().ok_or(INVALID)?;
                if token.is_empty() {
                    continue;
                }
                let entry = Entry::read(row, token, false)?;
                if !seen.insert(entry.id.clone()) {
                    return Err(INVALID);
                }
                records.push(entry);
            }
        }
        let legacy = &cloud["keys"][provider];
        if !legacy.is_null() && !seen.contains("legacy-primary") {
            let token = legacy.as_str().ok_or(INVALID)?;
            if !token.is_empty() {
                records.push(Entry::read(&Value::Null, token, true)?);
            }
        }
        records.sort_unstable_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
        let strategy = match &cloud["pool_strategies"][provider] {
            Value::Null => Strategy::Priority,
            Value::String(s) if s == "priority" || s.is_empty() => Strategy::Priority,
            Value::String(s) if s == "round_robin" => Strategy::RoundRobin,
            _ => return Err(INVALID),
        };
        let cursor = match &cloud["pool_cursors"][provider] {
            Value::Null => 0,
            value => usize::try_from(value.as_u64().ok_or(INVALID)?).map_err(|_| INVALID)?,
        };
        Ok(Self {
            records,
            base: destination(&cloud["provider_options"][provider])?,
            strategy,
            cursor,
            revision: cloud["credential_revisions"][provider]
                .as_u64()
                .unwrap_or_default(),
        })
    }

    fn next(&self, now: u64) -> Option<(&Entry, usize)> {
        let mut ready = self.records.iter().filter(|row| row.eligible(now));
        let count = ready.clone().count();
        if count == 0 {
            return None;
        }
        let offset = match self.strategy {
            Strategy::Priority => 0,
            Strategy::RoundRobin => self.cursor % count,
        };
        Some((ready.nth(offset)?, (offset + 1) % count))
    }

    fn resolve(
        &mut self,
        store: &CredentialStore,
        key: &str,
        approved: &Destination,
        now: u64,
        source: Option<CredentialSource>,
    ) -> Result<Option<Lease>> {
        let Some((row, next)) = self.next(now) else {
            return Ok(None);
        };
        let bound = row.destination.as_ref().or(self.base.as_ref());
        if bound.is_some_and(|value| value != approved)
            || (source == Some(CredentialSource::Inference) && bound.is_none())
        {
            return Err(CredentialError::InvalidDestination);
        }
        let secret = store.unseal(&row.token)?;
        let lease = Lease {
            provider: key.to_owned(),
            credential_id: row.id.clone(),
            cooldown_slot: row.cooldown_slot(),
            source: source.unwrap_or(row.source),
            destination: approved.clone(),
            secret,
            identity: Arc::downgrade(&row.identity),
        };
        if row.destination.is_none() && self.base.is_none() {
            self.base = Some(approved.clone());
        }
        if self.strategy == Strategy::RoundRobin {
            self.cursor = next;
        }
        Ok(Some(lease))
    }
}

pub struct CredentialPools {
    store: CredentialStore,
    pools: Mutex<HashMap<String, Pool>>,
}

impl CredentialPools {
    pub fn verify_store(&self, store: &CredentialStore) -> Result<()> {
        let challenge = b"\0variant1.service-store.v1";
        let proof = self.store.0.seal(challenge)?;
        if store.0.unseal(&proof)?.as_slice() != challenge {
            return Err(CredentialError::Unavailable);
        }
        Ok(())
    }

    pub fn validity(row: &Value) -> Result<(Option<u64>, u64)> {
        let end = timestamp(row, "expires_at")?;
        let start = timestamp(row, "cooldown_until")?;
        Ok((
            (end > 0.0).then_some(end.floor() as u64),
            start.ceil() as u64,
        ))
    }

    pub fn from_settings(settings: &Value, store: CredentialStore) -> Result<Self> {
        let cloud = &settings["cloud"];
        if !settings.is_object() || !(cloud.is_object() || cloud.is_null()) {
            return Err(INVALID);
        }
        for name in [
            "credential_pools",
            "keys",
            "pool_strategies",
            "pool_cursors",
            "provider_options",
        ] {
            if !cloud[name].is_null() && !cloud[name].is_object() {
                return Err(INVALID);
            }
        }
        let mut pools = HashMap::new();
        for field in ["credential_pools", "keys"] {
            for (name, _) in cloud[field].as_object().into_iter().flatten() {
                if !valid_name(name) {
                    return Err(INVALID);
                }
                if !pools.contains_key(name) {
                    pools.insert(name.to_owned(), Pool::read(cloud, name)?);
                }
            }
        }
        Ok(Self {
            store,
            pools: Mutex::new(pools),
        })
    }

    pub fn summary(&self, provider: &str, now: u64) -> Result<PoolSummary> {
        let pools = self
            .pools
            .lock()
            .map_err(|_| CredentialError::Unavailable)?;
        let Some(pool) = pools.get(provider) else {
            return Ok(PoolSummary::default());
        };
        Ok(PoolSummary {
            stored: pool.records.len(),
            enabled: pool.records.iter().filter(|row| row.enabled).count(),
            eligible: pool.records.iter().filter(|row| row.eligible(now)).count(),
            strategy: pool.strategy,
            revision: pool.revision,
        })
    }

    fn resolve(
        &self,
        provider: &str,
        base: &Destination,
        now: u64,
        source: Option<CredentialSource>,
    ) -> Result<Option<Lease>> {
        if !valid_name(provider) {
            return Err(INVALID);
        }
        let mut pools = self
            .pools
            .lock()
            .map_err(|_| CredentialError::Unavailable)?;
        let Some(pool) = pools.get_mut(provider) else {
            return Ok(None);
        };
        pool.resolve(&self.store, provider, base, now, source)
    }

    pub fn resolve_model(&self, provider: &str, base_url: &str, now: u64) -> Result<Option<Lease>> {
        if provider.starts_with("service-") {
            return Err(INVALID);
        }
        self.resolve(provider, &Destination::new(base_url)?, now, None)
    }

    pub(crate) fn next_model_slot(&self, provider: &str, now: u64) -> Option<[u8; 32]> {
        let pools = self.pools.lock().ok()?;
        Some(pools.get(provider)?.next(now)?.0.cooldown_slot())
    }

    pub(crate) fn admits_model(
        &self,
        provider: &str,
        base_url: &str,
        fixed_provider: bool,
        now: u64,
    ) -> Result<bool> {
        let approved = Destination::new(base_url)?;
        let pools = self
            .pools
            .lock()
            .map_err(|_| CredentialError::Unavailable)?;
        let Some(pool) = pools.get(provider) else {
            return Ok(false);
        };
        if pool.base.as_ref().is_some_and(|bound| bound != &approved) {
            return Ok(false);
        }
        let mut eligible = false;
        for row in pool.records.iter().filter(|row| row.eligible(now)) {
            let prefix = if cfg!(windows) { "dpapi:" } else { "fernet:" };
            let bound = row
                .destination
                .as_ref()
                .map_or(fixed_provider, |base| base == &approved);
            if !bound || row.token.strip_prefix(prefix).is_none_or(str::is_empty) {
                return Ok(false);
            }
            eligible = true;
        }
        Ok(eligible)
    }

    pub fn resolve_service(
        &self,
        service: &str,
        provider: &str,
        base_url: &str,
        shared_provider: Option<&str>,
        now: u64,
    ) -> Result<Option<Lease>> {
        let key = service_key(service, provider)?;
        let base = Destination::new(base_url)?;
        if let Some(lease) = self.resolve(&key, &base, now, Some(CredentialSource::Service))? {
            return Ok(Some(lease));
        }
        match shared_provider {
            Some(name) if name.starts_with("service-") => Err(INVALID),
            Some(name) => self.resolve(name, &base, now, Some(CredentialSource::Inference)),
            None => Ok(None),
        }
    }

    fn update(&self, lease: &Lease, until: u64) -> Result<()> {
        let mut pools = self
            .pools
            .lock()
            .map_err(|_| CredentialError::Unavailable)?;
        let row = pools
            .get_mut(lease.provider())
            .and_then(|pool| {
                pool.records
                    .iter_mut()
                    .find(|entry| Arc::downgrade(&entry.identity).ptr_eq(&lease.identity))
            })
            .ok_or(CredentialError::StaleLease)?;
        if until != 0 {
            row.identity = Arc::new(());
        }
        row.cooldown_until = until;
        Ok(())
    }

    pub fn mark_success(&self, lease: &Lease) -> Result<()> {
        self.update(lease, 0)
    }

    pub fn mark_failure(
        &self,
        lease: &Lease,
        status: u16,
        retry_after: Option<u64>,
        now: u64,
    ) -> Result<()> {
        let seconds = match status {
            400 | 404 | 413 | 415 | 422 => return Ok(()),
            401 | 403 => 3600,
            402 => 21600,
            429 => retry_after.unwrap_or(60).clamp(1, 86400),
            _ => 30,
        };
        self.update(lease, now.saturating_add(seconds))
    }
}
