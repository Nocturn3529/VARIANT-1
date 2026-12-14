use super::super::identity::require_fresh;
use super::{config, store, stored, Grant, Settings};
use crate::gateway::{identifier, ingress, text, State};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const OWNER: &str = "native_plugin_owner_v1";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Poll {
    nonce: String,
    binding: [u8; 32],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Owner {
    pub(super) grant: Grant,
    pub(super) principal_id: String,
    pub(super) cursor: i64,
    round: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Poll>,
}

impl Owner {
    pub(super) fn load(state: &mut State, grant: &Grant) -> Result<Self> {
        let cfg = config::load(&state.config)?;
        Self::read(&state.writer()?.db, &cfg, grant)
    }

    fn read(db: &Connection, cfg: &Value, grant: &Grant) -> Result<Self> {
        let name = grant.adapter.as_str();
        let saved = stored(db, name, OWNER)?;
        if !saved.is_null() {
            let owner: Self = serde_json::from_value(saved)?;
            let cursor: Option<i64> = db
                .query_row(
                    "SELECT cursor FROM messaging_adapter_cursor WHERE adapter=?",
                    [name],
                    |row| row.get(0),
                )
                .optional()?;
            ensure!(
                &owner.grant == grant
                    && owner.cursor >= 0
                    && (cursor == Some(owner.cursor)
                        || (owner.round == 0 && owner.cursor == 0 && cursor.is_none())),
                "plugin grant or cursor changed"
            );
            if owner.principal_id.is_empty() {
                ensure!(
                    owner.pending.is_some() && owner.round == 0 && owner.cursor == 0,
                    "unbound plugin poll"
                );
                require_fresh(db, cfg, name, Some(OWNER))?;
            } else {
                proof(&owner.principal_id)?;
            }
            return Ok(owner);
        }
        require_fresh(db, cfg, name, None)?;
        Ok(Self {
            grant: grant.clone(),
            principal_id: String::new(),
            cursor: 0,
            round: 0,
            pending: None,
        })
    }

    fn binding(&self, settings: &Settings) -> Result<[u8; 32]> {
        let encoded = serde_json::to_vec(&(
            &self.grant,
            &self.principal_id,
            self.cursor,
            self.round,
            settings.encrypted,
            &settings.config,
        ))?;
        Ok(Sha256::digest(encoded).into())
    }

    pub(super) fn startup_settings(&self, candidate: Result<Settings>) -> Result<Option<Settings>> {
        if self.principal_id.is_empty() && self.pending.is_none() {
            return candidate.map(Some);
        }
        Ok(candidate
            .ok()
            .filter(|settings| self.verify_settings(settings).is_ok()))
    }

    fn verify_settings(&self, settings: &Settings) -> Result<()> {
        if let Some(poll) = &self.pending {
            ensure!(
                poll.nonce.strip_prefix("poll_").is_some_and(|id| {
                    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
                }) && poll.binding == self.binding(settings)?,
                "pending messaging poll identity changed"
            );
        }
        Ok(())
    }

    pub(super) fn begin(
        state: &mut State,
        grant: &Grant,
        settings: &Settings,
    ) -> Result<(Self, String, bool)> {
        let cfg = config::load(&state.config)?;
        ensure!(config::enabled(&cfg, &grant.adapter), "adapter disabled");
        state.writer()?.write(|db| {
            let mut owner = Self::read(db, &cfg, grant)?;
            owner.verify_settings(settings)?;
            if let Some(poll) = &owner.pending {
                let nonce = poll.nonce.clone();
                return Ok((owner, nonce, true));
            }
            let nonce = crate::sessions::id("poll")?;
            owner.pending = Some(Poll {
                nonce: nonce.clone(),
                binding: owner.binding(settings)?,
            });
            store(db, &grant.adapter, OWNER, &json!(owner))?;
            Ok((owner, nonce, false))
        })
    }

    pub(super) fn key(&self) -> String {
        format!(
            "messaging:{}:poll:{}:{}",
            self.grant.adapter, self.round, self.cursor
        )
    }

    pub(super) fn accept(
        mut self,
        state: &mut State,
        result: &Value,
        settings: &Settings,
    ) -> Result<Self> {
        let adapter = self.grant.adapter.clone();
        let name = adapter.as_str();
        ensure!(
            self.pending.is_some() && self == Self::load(state, &self.grant)?,
            "messaging owner changed"
        );
        self.verify_settings(settings)?;
        let principal = proof(text(result, "principal_id"))?;
        ensure!(
            self.principal_id.is_empty() || self.principal_id == principal,
            "plugin principal changed"
        );
        let next = result["cursor"]
            .as_i64()
            .filter(|v| *v >= self.cursor)
            .context("invalid plugin cursor")?;
        let batch = result["messages"]
            .as_array()
            .filter(|v| v.len() <= 500)
            .context("invalid plugin batch")?;
        let cfg = config::load(&state.config)?;
        ensure!(config::enabled(&cfg, name), "messaging adapter disabled");
        let prefix = text(&cfg["adapters"][name], "prefix");
        let mut seen = std::collections::HashMap::new();
        for raw in batch {
            ensure!(
                raw.get("principal_id").is_none_or(|v| v == principal),
                "foreign message principal"
            );
            let (id, payload) = ingress::payload(name, raw, prefix)?;
            proof(&id.conversation_id)?;
            proof(&id.message_id)?;
            proof(text(raw, "user_id"))?;
            if let Some(previous) = seen.insert(id.ticket_id(), payload.clone()) {
                ensure!(previous == payload, "inconsistent plugin message");
            }
        }
        if self.principal_id.is_empty() {
            state.writer()?.write(|db| {
                ensure!(
                    self == Self::read(db, &cfg, &self.grant)?,
                    "messaging owner changed"
                );
                self.principal_id = principal.to_owned();
                let binding = self.binding(settings)?;
                self.pending
                    .as_mut()
                    .context("missing messaging poll")?
                    .binding = binding;
                store(db, name, OWNER, &json!(self))
            })?;
        }
        for raw in batch {
            ingress::receive(state, name, raw, None)?;
        }
        state.writer()?.write(|db| {
            ensure!(
                self == Self::read(db, &cfg, &self.grant)?,
                "messaging owner changed"
            );
            self.cursor = next;
            self.round = self
                .round
                .checked_add(1)
                .context("plugin poll limit reached")?;
            self.pending = None;
            ingress::advance(db, name, Some(next))?;
            store(db, name, OWNER, &json!(self))
        })?;
        Ok(self)
    }
}

pub(super) fn proof(value: &str) -> Result<&str> {
    ensure!(!value.contains("[redacted]"), "invalid plugin identity");
    identifier(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::Gateway;
    use tempfile::{tempdir, TempDir};

    fn fixture() -> Result<(TempDir, Gateway, Grant, Settings)> {
        let dir = tempdir()?;
        let gateway = Gateway::open(dir.path())?;
        drop(gateway.transport("slack", &[5; 32])?);
        let config = gateway.state.lock().unwrap().config.clone();
        let mut cfg = config::load(&config)?;
        cfg["enabled"] = true.into();
        cfg["adapters"]["slack"] = json!({"enabled":true,"allow_all":true});
        config::save(&config, &cfg)?;
        let grant = Grant {
            adapter: "slack".into(),
            package_id: "fixture".into(),
            package_digest: "a".repeat(64),
            contribution_id: "adapter".into(),
        };
        let settings = Settings {
            revision: 2,
            encrypted: [6; 32],
            config: json!({"prefix":"private-fixture-field"}),
        };
        Ok((dir, gateway, grant, settings))
    }

    #[test]
    fn pending_poll_resumes_only_with_its_grant_settings_and_encrypted_record() -> Result<()> {
        let (dir, gateway, grant, settings) = fixture()?;
        let (key, nonce) = {
            let mut state = gateway.state.lock().unwrap();
            let (owner, nonce, resumed) = Owner::begin(&mut state, &grant, &settings)?;
            assert!(!resumed);
            assert!(owner.principal_id.is_empty());
            let record = stored(&state.writer()?.db, "slack", OWNER)?;
            assert!(!record.to_string().contains("private-fixture-field"));
            (owner.key(), nonce)
        };
        drop(gateway);
        let gateway = Gateway::open(dir.path())?;
        drop(gateway.transport("slack", &[7; 32])?);
        let mut state = gateway.state.lock().unwrap();
        let mut changed = settings.clone();
        changed.encrypted = [8; 32];
        assert!(Owner::begin(&mut state, &grant, &changed).is_err());
        changed = settings.clone();
        changed.config["prefix"] = "other".into();
        assert!(Owner::begin(&mut state, &grant, &changed).is_err());
        let mut other = grant.clone();
        other.package_digest = "b".repeat(64);
        assert!(Owner::begin(&mut state, &other, &settings).is_err());
        let mut restored = settings.clone();
        restored.revision = 0;
        let (owner, binding, resumed) = Owner::begin(&mut state, &grant, &restored)?;
        assert!(resumed);
        assert_eq!(binding, nonce);
        assert_eq!(owner.key(), key);
        let result = json!({"principal_id":"same","cursor":9,"messages":[]});
        let current = owner.clone().accept(&mut state, &result, &restored)?;
        assert_eq!(current.principal_id, "same");
        assert_eq!(current.cursor, 9);
        assert!(current.pending.is_none());
        assert!(owner.accept(&mut state, &result, &restored).is_err());
        let (next, next_nonce, resumed) = Owner::begin(&mut state, &grant, &settings)?;
        assert!(!resumed);
        assert_ne!(next_nonce, nonce);
        assert_ne!(next.key(), key);
        let other = json!({"principal_id":"other","cursor":10,"messages":[]});
        assert!(next.accept(&mut state, &other, &settings).is_err());
        assert_eq!(Owner::load(&mut state, &grant)?.cursor, 9);
        Ok(())
    }

    #[test]
    fn missing_settings_quarantine_only_previously_bound_or_pending_adapters() -> Result<()> {
        let (_dir, gateway, grant, settings) = fixture()?;
        let mut state = gateway.state.lock().unwrap();
        let missing = || Err(anyhow::anyhow!("missing adapter field"));
        let fresh = Owner::load(&mut state, &grant)?;
        assert!(fresh.startup_settings(missing()).is_err());
        let (pending, _, _) = Owner::begin(&mut state, &grant, &settings)?;
        assert!(pending.startup_settings(missing())?.is_none());
        let mut rotated = settings.clone();
        rotated.encrypted = [8; 32];
        assert!(pending.startup_settings(Ok(rotated.clone()))?.is_none());
        assert!(pending.startup_settings(Ok(settings.clone()))?.is_some());
        let batch = json!({"principal_id":"same","cursor":3,"messages":[]});
        let pinned = pending.accept(&mut state, &batch, &settings)?;
        assert!(pinned.startup_settings(missing())?.is_none());
        assert!(pinned.startup_settings(Ok(rotated))?.is_some());
        assert_eq!(Owner::load(&mut state, &grant)?.cursor, 3);
        Ok(())
    }

    #[test]
    fn an_old_poll_cannot_join_a_fresh_listener_after_its_marker_is_removed() -> Result<()> {
        let (_dir, gateway, grant, settings) = fixture()?;
        let mut state = gateway.state.lock().unwrap();
        let (old, previous, _) = Owner::begin(&mut state, &grant, &settings)?;
        state.writer()?.db.execute(
            "DELETE FROM messaging_adapter_state WHERE adapter='slack'",
            [],
        )?;
        let (current, nonce, resumed) = Owner::begin(&mut state, &grant, &settings)?;
        assert!(!resumed);
        assert_eq!(old.key(), current.key());
        assert_ne!(previous, nonce);
        let batch = json!({"principal_id":"foreign","cursor":3,"messages":[]});
        assert!(old.accept(&mut state, &batch, &settings).is_err());
        assert!(Owner::load(&mut state, &grant)? == current);
        assert!(current.principal_id.is_empty());
        Ok(())
    }

    #[test]
    fn removed_or_mismatched_legacy_owner_cannot_bind_pending_work() -> Result<()> {
        let (_dir, gateway, grant, settings) = fixture()?;
        let mut state = gateway.state.lock().unwrap();
        let (owner, _, _) = Owner::begin(&mut state, &grant, &settings)?;
        let first = json!({"principal_id":"same","cursor":4,"messages":[]});
        owner.accept(&mut state, &first, &settings)?;
        let saved = stored(&state.writer()?.db, "slack", OWNER)?;
        assert!(saved.get("pending").is_none());
        state.writer()?.db.execute(
            "UPDATE messaging_adapter_cursor SET cursor=5 WHERE adapter='slack'",
            [],
        )?;
        assert!(Owner::begin(&mut state, &grant, &settings).is_err());
        state.writer()?.db.execute(
            "DELETE FROM messaging_adapter_state WHERE adapter='slack'",
            [],
        )?;
        assert!(Owner::begin(&mut state, &grant, &settings).is_err());
        assert!(stored(&state.writer()?.db, "slack", OWNER)?.is_null());
        Ok(())
    }
}
