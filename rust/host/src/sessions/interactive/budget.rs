pub(super) mod child;

use super::{id, now, schema, validate, Ledger};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use variant1_kernel_supervisor::bridge::parse_payload;

const KEYS: [&str; 4] = ["cost_usd", "provider_calls", "tokens", "wall_time_s"];
const EXHAUSTED: &str = "paused_budget_exhausted";
const INVALID: &str = "invalid_session_budget";

struct Budget {
    limits: Value,
    used: Value,
    state: String,
}

fn counters(text: &str) -> Result<Value> {
    ensure!(text.len() <= 65536, INVALID);
    let values = parse_payload(text.as_bytes()).context(INVALID)?;
    let fields = values.as_object().context(INVALID)?;
    ensure!(
        fields.len() <= 256
            && fields.iter().all(|(name, v)| {
                !name.is_empty()
                    && name.trim() == name
                    && name.len() <= 128
                    && !name.chars().any(char::is_control)
                    && v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
            }),
        INVALID
    );
    Ok(values)
}

impl Budget {
    fn load(db: &Connection, chat: &str) -> Result<Self> {
        let mut stmt=db.prepare_cached("SELECT continuation_state,budget_limits_json,budget_used_json FROM astb_chat_runtime WHERE chat_id=?")?;
        let mut rows = stmt.query([chat])?;
        Self::from_row(rows.next()?.context(INVALID)?)
    }

    fn from_row(row: &rusqlite::Row<'_>) -> Result<Self> {
        let limits = counters(row.get_ref(1)?.as_str()?)?;
        let used = counters(row.get_ref(2)?.as_str()?)?;
        ensure!(
            limits
                .as_object()
                .context(INVALID)?
                .iter()
                .all(|(name, limit)| KEYS.contains(&name.as_str()) || limit.as_f64() == Some(0.0)),
            INVALID
        );
        Ok(Self {
            state: row.get(0)?,
            limits,
            used,
        })
    }

    fn limited(&self, key: &str) -> bool {
        self.limits[key].as_f64().unwrap_or_default() > 0.0
    }

    fn stopped(&self, db: &Connection, chat: &str) -> Result<bool> {
        Ok(self.exhausted() || child::waiting(db, chat, self, true)?)
    }

    fn exhausted(&self) -> bool {
        self.state == EXHAUSTED || self.at_limit()
    }

    fn at_limit(&self) -> bool {
        KEYS.iter().any(|key| {
            self.limited(key)
                && self.used[key].as_f64().unwrap_or_default()
                    >= self.limits[key].as_f64().unwrap_or_default()
        })
    }
}

pub(super) fn blocked(db: &Connection, chat: &str) -> Option<&'static str> {
    match Budget::load(db, chat).and_then(|budget| budget.stopped(db, chat)) {
        Ok(stopped) => stopped.then_some(EXHAUSTED),
        Err(_) => Some(INVALID),
    }
}

impl Ledger {
    pub fn budget_review(db: &Connection) -> Result<std::collections::BTreeMap<&'static str, u64>> {
        let mut totals = std::collections::BTreeMap::new();
        let mut query = db.prepare(&format!(
            "SELECT continuation_state,budget_limits_json,budget_used_json,chat_id
             FROM astb_chat_runtime WHERE {}",
            schema::WRITABLE
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let reason = match Budget::from_row(row) {
                Err(_) => "session_budgets_invalid",
                Ok(b) if b.at_limit() => "session_limits_reached",
                Ok(b) if b.state == EXHAUSTED => "session_budgets_paused",
                Ok(b) if child::waiting(db, row.get_ref(3)?.as_str()?, &b, true)? => {
                    "session_budgets_pending"
                }
                Ok(_) => continue,
            };
            *totals.entry(reason).or_default() += 1;
        }
        Ok(totals)
    }

    pub fn budget_state(&self, chat: &str) -> Result<Value> {
        validate(chat, 256)?;
        self.transaction(false,|db|{
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM astb_chat_runtime WHERE chat_id=?)",[chat],|row|row.get::<_,bool>(0))? {
                return Ok(json!({"budget_used":{},"budget_limits":{},"continuation_state":"ready","budget_blocker":null}));
            }
            schema::writable(db,chat)?;
            let Ok(b)=Budget::load(db,chat) else {
                return Ok(json!({"budget_blocker":INVALID}));
            };
            Ok(json!({"budget_used":b.used,"budget_limits":b.limits,"continuation_state":b.state,
                "budget_blocker":b.stopped(db,chat)?.then_some(EXHAUSTED)}))
        })
    }
}

fn number(value: f64) -> String {
    if value == 0.0 {
        return "0.0".into();
    }
    if (1e-4..1e16).contains(&value) {
        return format!("{value:?}");
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("finite scientific notation");
    let exponent: i32 = exponent.parse().expect("numeric exponent");
    format!("{mantissa}e{exponent:+03}")
}

pub(super) fn usage(receipt: &Value) -> Result<([f64; 4], String)> {
    let mut values = [0.0; 4];
    for (amount, key) in
        values
            .iter_mut()
            .zip(["cost_usd", "llm_calls", "total_tokens", "wall_time_s"])
    {
        if let Some(value) = receipt.get(key).filter(|v| !v.is_null()) {
            *amount = value
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .context("invalid run usage")?;
        }
    }
    let [cost, calls, tokens, wall] = values.map(number);
    let encoded = format!(
        r#"{{"cost_usd":{cost},"provider_calls":{calls},"tokens":{tokens},"wall_time_s":{wall}}}"#
    );
    Ok((values, encoded))
}

pub(super) fn charge(db: &Connection, chat: &str, run: &str, receipt: &Value) -> Result<()> {
    ensure!(receipt["run_id"] == run, "budget run mismatch");
    let (amounts, encoded) = usage(receipt)?;
    if let Some(prior) = db
        .query_row(
            "SELECT usage_json FROM astb_budget_charge WHERE chat_id=? AND run_id=?",
            [chat, run],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        ensure!(prior == encoded, "budget_run_conflict");
        return Ok(());
    }
    let mut budget = Budget::load(db, chat)?;
    for (key, amount) in KEYS.into_iter().zip(amounts) {
        let total = budget.used[key].as_f64().unwrap_or_default() + amount;
        ensure!(total.is_finite(), INVALID);
        budget.used[key] = total.into();
    }
    let used = serde_json::to_string(&budget.used)?;
    ensure!(used.len() <= 65536, INVALID);
    let incomplete = amounts[1] > 0.0
        && ((budget.limited("cost_usd") && receipt["cost_known"] == false)
            || (budget.limited("tokens") && receipt["tokens_known"] == false));
    if budget.exhausted() || incomplete {
        budget.state = EXHAUSTED.into();
    }
    let event = id("budget")?;
    let stamp = now()?;
    ensure!(db.execute(
        "UPDATE astb_chat_runtime SET budget_used_json=?, continuation_state=?, updated_at=?, version=version+1 WHERE chat_id=?",
        params![used,budget.state,stamp,chat])?==1,"budget_update_failed");
    ensure!(db.execute("INSERT INTO astb_budget_event(event_id,chat_id,run_id,usage_json,created_at) VALUES(?,?,?,?,?)",
        params![event,chat,run,encoded,stamp])?==1,"budget_event_failed");
    ensure!(db.execute("INSERT INTO astb_budget_charge(chat_id,run_id,usage_json,event_id,created_at) VALUES(?,?,?,?,?)",
        params![chat,run,encoded,event,stamp])?==1,"budget_charge_failed");
    Ok(())
}

pub(super) fn hold_unmeasured(db: &Connection, chat: &str, run: &str) -> Result<()> {
    let charge: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM astb_budget_charge WHERE chat_id=? AND run_id=?)",
        [chat, run],
        |r| r.get(0),
    )?;
    if !charge && Budget::load(db, chat).is_ok_and(|b| KEYS.iter().any(|k| b.limited(k))) {
        ensure!(db.execute("UPDATE astb_chat_runtime SET continuation_state=?,updated_at=?,version=version+1 WHERE chat_id=?",
            params![EXHAUSTED,now()?,chat])?==1,"budget_hold_failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_matches_python_float_encoding() -> Result<()> {
        let (_, text) = usage(
            &serde_json::json!({"cost_usd":1e-8,"llm_calls":3,"total_tokens":112,"wall_time_s":0.001}),
        )?;
        assert_eq!(
            text,
            r#"{"cost_usd":1e-08,"provider_calls":3.0,"tokens":112.0,"wall_time_s":0.001}"#
        );
        assert_eq!(number(0.0001), "0.0001");
        assert_eq!(number(1e16), "1e+16");
        Ok(())
    }
}
