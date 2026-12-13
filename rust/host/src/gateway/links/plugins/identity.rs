use super::{config, store, stored, Grant};
use crate::gateway::{identifier, ingress, text, State};
use anyhow::{ensure, Context, Result};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const OWNER: &str = "native_plugin_owner_v1";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Owner {
    pub(super) grant: Grant,
    pub(super) principal_id: String,
    pub(super) cursor: i64,
    round: u64,
}

impl Owner {
    pub(super) fn load(state: &mut State, grant: &Grant) -> Result<Self> {
        let name = grant.adapter.as_str();
        let db = &state.writer()?.db;
        let saved = stored(db, name, OWNER)?;
        let cursor: Option<i64> = db
            .query_row(
                "SELECT cursor FROM messaging_adapter_cursor WHERE adapter=?",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if !saved.is_null() {
            let owner: Self = serde_json::from_value(saved)?;
            ensure!(
                &owner.grant == grant
                    && owner.cursor >= 0
                    && (cursor == Some(owner.cursor)
                        || (owner.round == 0 && owner.cursor == 0 && cursor.is_none())),
                "plugin grant or cursor changed"
            );
            proof(&owner.principal_id)?;
            return Ok(owner);
        }
        let history: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messaging_adapter_state WHERE adapter=?1)
                OR EXISTS(SELECT 1 FROM messaging_ingress WHERE adapter=?1)
                OR EXISTS(SELECT 1 FROM messaging_outbox WHERE adapter=?1)
                OR EXISTS(SELECT 1 FROM messaging_native_ticket WHERE instr(route_key,?1||':')=1)",
            [name],
            |row| row.get(0),
        )?;
        let cfg = config::load(&state.config)?;
        let prior = cfg["sessions"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.starts_with(&format!("{name}:")))
            || ["approved", "pending"].iter().any(|group| {
                cfg["pairing"][group]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["platform"] == name)
            });
        ensure!(
            !history && cursor.is_none() && !prior,
            "existing messaging adapter has no verified owner"
        );
        Ok(Self {
            grant: grant.clone(),
            principal_id: String::new(),
            cursor: 0,
            round: 0,
        })
    }

    pub(super) fn key(&self) -> String {
        format!(
            "messaging:{}:poll:{}:{}",
            self.grant.adapter, self.round, self.cursor
        )
    }

    pub(super) fn accept(mut self, state: &mut State, result: &Value) -> Result<Self> {
        let name = self.grant.adapter.as_str();
        ensure!(
            self == Self::load(state, &self.grant)?,
            "messaging owner changed"
        );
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
            self.principal_id = principal.to_owned();
            state
                .writer()?
                .write(|db| store(db, name, OWNER, &json!(self)))?;
        }
        for raw in batch {
            ingress::receive(state, name, raw, None)?;
        }
        self.cursor = next;
        self.round = self
            .round
            .checked_add(1)
            .context("plugin poll limit reached")?;
        state.writer()?.write(|db| {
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
