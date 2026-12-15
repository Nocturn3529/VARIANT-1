use super::{config, store, stored, Link, FAILED};
use crate::gateway::State;
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

pub(super) mod offline;

pub(super) fn quarantine(state: &mut State, name: &str) {
    state.increment("errors");
    state.failed.insert(name.to_owned());
}

pub(super) fn require_fresh(
    db: &Connection,
    cfg: &Value,
    adapter: &str,
    pending_owner: Option<&str>,
) -> Result<()> {
    unbound(cfg, adapter)?;
    unused(db, adapter, pending_owner, true)
}

pub(super) fn unused(
    db: &Connection,
    adapter: &str,
    pending_owner: Option<&str>,
    native: bool,
) -> Result<()> {
    let history: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM messaging_adapter_cursor WHERE adapter=?1)
            OR EXISTS(SELECT 1 FROM messaging_adapter_state WHERE adapter=?1 AND key IS NOT ?2)
            OR EXISTS(SELECT 1 FROM messaging_ingress WHERE adapter=?1)
            OR EXISTS(SELECT 1 FROM messaging_outbox WHERE adapter=?1)",
        (adapter, pending_owner),
        |row| row.get(0),
    )?;
    ensure!(!history, "existing messaging adapter has no verified owner");
    if native || db.table_exists(None, "messaging_native_ticket")? {
        let ticket: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messaging_native_ticket WHERE instr(route_key,?1||':')=1)",
            [adapter],
            |row| row.get(0),
        )?;
        ensure!(!ticket, "existing messaging adapter has no verified owner");
    }
    Ok(())
}

pub(super) fn unbound(cfg: &Value, adapter: &str) -> Result<()> {
    let prefix = format!("{adapter}:");
    let bound = cfg["sessions"]
        .as_object()
        .context("missing messaging routes")?
        .keys()
        .any(|key| key.starts_with(&prefix));
    let paired = ["approved", "pending"].into_iter().any(|group| {
        cfg["pairing"][group]
            .as_array()
            .is_none_or(|rows| rows.iter().any(|row| row["platform"] == adapter))
    });
    ensure!(
        !bound && !paired,
        "existing messaging adapter has no verified owner"
    );
    Ok(())
}

fn bot(value: &str) -> Result<()> {
    ensure!(
        value
            .parse::<i64>()
            .is_ok_and(|id| id > 0 && id.to_string() == value),
        "invalid Telegram principal"
    );
    Ok(())
}

fn telegram(db: &Connection, cfg: &Value) -> Result<Option<String>> {
    let current = stored(db, "telegram", "bot_user_id")?;
    if current.is_null() {
        require_fresh(db, cfg, "telegram", None)?;
        return Ok(None);
    }
    let id = current.as_str().context("invalid Telegram principal")?;
    bot(id)?;
    Ok(Some(id.to_owned()))
}

pub(super) fn expected_bot(state: &mut State) -> Result<Option<String>> {
    let cfg = config::load(&state.config)?;
    telegram(&state.writer()?.db, &cfg)
}

pub(super) fn pin_bot(state: &mut State, expected: Option<String>, id: &str) -> Result<()> {
    let cfg = config::load(&state.config)?;
    ensure!(config::enabled(&cfg, "telegram"), "adapter disabled");
    bot(id)?;
    state.writer()?.write(|db| {
        ensure!(
            telegram(db, &cfg)? == expected && expected.as_deref().is_none_or(|old| old == id),
            "different messaging principal"
        );
        if expected.is_none() {
            store(db, "telegram", "bot_user_id", &json!(id))?;
        }
        Ok(())
    })
}

impl Link {
    pub(super) async fn check_bot(&self, bot: &str) -> Result<()> {
        if !self.telegram() {
            return Ok(());
        }
        let expected = bot.to_owned();
        let result = self
            .transport
            .run(move |state, adapter| {
                ensure!(
                    stored(&state.writer()?.db, adapter, "bot_user_id")? == expected,
                    "messaging principal changed"
                );
                Ok(())
            })
            .await;
        if result.is_err() {
            self.health().set(FAILED);
        }
        result
    }
}
