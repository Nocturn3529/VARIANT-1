use super::{field, regular, COUNTS};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{
    params, params_from_iter, types::Value as Sql, Connection, OpenFlags, OptionalExtension,
    TransactionBehavior,
};
use serde_json::{json, Value};
use std::{fmt::Write, path::Path, time::Duration};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS model_usage_request(
  ordinal INTEGER PRIMARY KEY AUTOINCREMENT,manifest_id TEXT NOT NULL UNIQUE,
  logical_call_id TEXT NOT NULL,attempt INTEGER NOT NULL,session_id TEXT NOT NULL,
  goal_id TEXT NOT NULL,run_id TEXT NOT NULL,provider TEXT NOT NULL,model TEXT NOT NULL,
  started_at REAL NOT NULL,metadata_json TEXT NOT NULL,usage_json TEXT,
  response_json TEXT NOT NULL DEFAULT '{}',outcome TEXT NOT NULL DEFAULT 'pending');
CREATE INDEX IF NOT EXISTS model_usage_session ON model_usage_request(session_id,ordinal);
CREATE INDEX IF NOT EXISTS model_usage_goal ON model_usage_request(goal_id,ordinal);
CREATE TABLE IF NOT EXISTS model_usage_meta(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
";

pub(super) struct Ledger {
    db: Connection,
    rollup: String,
}

fn operations() -> (String, String) {
    let mut columns = vec![
        "requests".to_string(),
        "usage_observed_requests".to_string(),
    ];
    let mut fields =
        "requests INTEGER NOT NULL DEFAULT 0,usage_observed_requests INTEGER NOT NULL DEFAULT 0"
            .to_owned();
    for key in COUNTS {
        for suffix in ["", "_known_requests", "_reported_requests"] {
            let name = format!("{key}{suffix}");
            let ty = if name == "cost_usd" {
                "REAL"
            } else {
                "INTEGER"
            };
            let _ = write!(fields, ",{name} {ty} NOT NULL DEFAULT 0");
            columns.push(name);
        }
    }
    let placeholders = vec!["?"; columns.len() + 2].join(",");
    let updates = columns
        .iter()
        .map(|name| format!("{name}={name}+excluded.{name}"))
        .collect::<Vec<_>>()
        .join(",");
    let table=format!("CREATE TABLE IF NOT EXISTS model_usage_rollup_v2(kind TEXT NOT NULL,identity TEXT NOT NULL,{fields},PRIMARY KEY(kind,identity))");
    let upsert=format!("INSERT INTO model_usage_rollup_v2(kind,identity,{}) VALUES({placeholders}) ON CONFLICT(kind,identity) DO UPDATE SET {updates}",columns.join(","));
    (table, upsert)
}

fn model_key(provider: &str, model: &str) -> Result<String> {
    let raw = format!(
        "[{}, {}]",
        serde_json::to_string(provider)?,
        serde_json::to_string(model)?
    );
    let mut ascii = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        if unit <= 126 {
            ascii.push(unit as u8 as char);
        } else {
            write!(ascii, "\\u{unit:04x}")?;
        }
    }
    Ok(ascii)
}

fn reported(value: &Value, key: &str) -> i64 {
    value["reported_fields"]
        .as_array()
        .is_some_and(|names| names.iter().any(|v| v == key)) as i64
}

struct Scope {
    session: String,
    goal: String,
    provider: String,
    model: String,
    started: f64,
}

impl Scope {
    fn read(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            session: row.get(0)?,
            goal: row.get(1)?,
            provider: row.get(2)?,
            model: row.get(3)?,
            started: row.get(4)?,
        })
    }

    fn update(
        &self,
        db: &Connection,
        sql: &str,
        request: bool,
        before: &Value,
        after: &Value,
    ) -> Result<()> {
        let day = DateTime::<Utc>::from_timestamp(self.started as i64, 0)
            .context("invalid request time")?
            .format("%Y-%m-%d")
            .to_string();
        let mut values = vec![
            Sql::Integer(request as i64),
            Sql::Integer(after.is_object() as i64 - before.is_object() as i64),
        ];
        for key in COUNTS {
            let (old, new) = (&before[key], &after[key]);
            let delta = if key == "cost_usd" {
                ensure!(
                    [old, new].iter().all(
                        |v| v.is_null() || v.as_f64().is_some_and(|n| (0.0..1e12).contains(&n))
                    ),
                    "invalid cost"
                );
                Sql::Real(new.as_f64().unwrap_or_default() - old.as_f64().unwrap_or_default())
            } else {
                ensure!(
                    [old, new].iter().all(|v| v.is_null()
                        || v.as_i64()
                            .is_some_and(|n| (0..=1_000_000_000_000).contains(&n))),
                    "invalid count"
                );
                Sql::Integer(new.as_i64().unwrap_or_default() - old.as_i64().unwrap_or_default())
            };
            values.push(delta);
            values.push(Sql::Integer(
                new.is_number() as i64 - old.is_number() as i64,
            ));
            values.push(Sql::Integer(reported(after, key) - reported(before, key)));
        }
        let mut update = db.prepare_cached(sql)?;
        let model = model_key(&self.provider, &self.model)?;
        for (kind, key) in [
            ("all", ""),
            ("session", &self.session),
            ("goal", &self.goal),
            ("model", &model),
            ("day", &day),
        ] {
            let pair = [Sql::Text(kind.to_owned()), Sql::Text(key.to_owned())];
            update.execute(params_from_iter(pair.iter().chain(&values)))?;
        }
        Ok(())
    }
}

fn usage(row: &rusqlite::Row) -> Result<Value> {
    let Some(raw) = row.get::<_, Option<String>>(5)? else {
        return Ok(Value::Null);
    };
    ensure!(raw.len() <= 65536, "oversized usage");
    let value = serde_json::from_str::<Value>(&raw)?;
    ensure!(value.is_object(), "invalid usage");
    Ok(value)
}

const EXISTING: &str =
    "SELECT session_id,goal_id,provider,model,started_at,usage_json FROM model_usage_request";

impl Ledger {
    pub(super) fn open(root: &Path) -> Result<Self> {
        let dir = root.join("data");
        std::fs::create_dir_all(&dir)?;
        ensure!(dir.canonicalize()? == dir, "invalid usage directory");
        let file = dir.join("model-usage.sqlite3");
        let exists = regular(&file)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            ensure!(
                !regular(&dir.join(format!("model-usage.sqlite3{suffix}")))? || exists,
                "orphaned usage file"
            );
        }
        let mut db = Connection::open_with_flags(
            &file,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        db.pragma_update(None, "trusted_schema", false)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(version == 0, "unsupported usage database");
        let valid:bool=db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type IN ('trigger','view'))
           AND (NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table')
           OR EXISTS(SELECT 1 FROM pragma_table_list WHERE name='model_usage_request' AND type='table'))",[],|r|r.get(0))?;
        ensure!(valid, "unexpected usage schema");
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        for name in ["finished_at", "duration_s"] {
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('model_usage_request') WHERE name=?)",[name],|r|r.get::<_,bool>(0))? {
                tx.execute(&format!("ALTER TABLE model_usage_request ADD COLUMN {name} REAL"),[])?;
            }
        }
        let (schema, rollup) = operations();
        let had_table = tx.table_exists(None, "model_usage_rollup_v2")?;
        tx.execute_batch(&schema)?;
        tx.prepare(&rollup)?;
        tx.prepare("SELECT ordinal,manifest_id,logical_call_id,attempt,session_id,goal_id,run_id,provider,model,started_at,metadata_json,usage_json,response_json,outcome,finished_at,duration_s FROM model_usage_request")?;
        let marker = tx
            .query_row(
                "SELECT value FROM model_usage_meta WHERE key='rollups-v2'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        match marker {
            Some(1) if had_table => (),
            None => {
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM model_usage_rollup_v2)",
                        [],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "ambiguous usage migration"
                );
                let mut query = tx.prepare(EXISTING)?;
                let mut rows = query.query([])?;
                while let Some(row) = rows.next()? {
                    Scope::read(row)?.update(&tx, &rollup, true, &Value::Null, &usage(row)?)?;
                }
                tx.execute(
                    "INSERT INTO model_usage_meta(key,value) VALUES('rollups-v2',1)",
                    [],
                )?;
            }
            _ => anyhow::bail!("incompatible usage rollups"),
        }
        tx.commit()?;
        Ok(Self { db, rollup })
    }

    pub(super) fn record(&mut self, manifest: &Value) -> Result<Option<i64>> {
        let run = &manifest["run"];
        let route = &manifest["route"];
        let mut metadata = json!({"parent_run_id":"","thread_id":"","source":run["source"],"step_id":"",
            "call_category":manifest["call_category"],"reasoning_effort":field(&manifest["generation"],"reasoning_effort"),
            "physical_mode":route["physical_mode"],"adapter":route["adapter"]});
        if route["retry_kind"] == "correction" {
            metadata["retry_kind"] = "correction".into();
        }
        let scope = Scope {
            session: field(run, "session_id").into(),
            goal: field(&run["work_scope"], "goal_id").into(),
            provider: field(route, "provider").into(),
            model: field(route, "model").into(),
            started: manifest["captured_at"]
                .as_f64()
                .context("invalid capture time")?,
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if manifest["call_category"] == "compaction"
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM model_usage_request WHERE manifest_id=?1)",
                [field(manifest, "manifest_id")],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        let ordinal=tx.query_row(
            "INSERT INTO model_usage_request(manifest_id,logical_call_id,attempt,session_id,goal_id,run_id,provider,model,started_at,metadata_json)
             VALUES(?,?,?,?,?,?,?,?,?,?) RETURNING ordinal",
            params![field(manifest,"manifest_id"),field(manifest,"logical_call_id"),1,scope.session,scope.goal,
                field(run,"run_id"),scope.provider,scope.model,scope.started,metadata.to_string()],|r|r.get(0))?;
        scope.update(&tx, &self.rollup, true, &Value::Null, &Value::Null)?;
        tx.commit()?;
        Ok(Some(ordinal))
    }

    pub(super) fn patch(
        &mut self,
        ordinal: i64,
        id: &str,
        counts: &Value,
        terminal: Option<(&str, f64, &Value)>,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (scope, previous) = {
            let mut query = tx.prepare_cached(&format!(
                "{EXISTING} WHERE ordinal=? AND manifest_id=? AND finished_at IS NULL"
            ))?;
            let mut rows = query.query(params![ordinal, id])?;
            let Some(row) = rows.next()? else {
                return Ok(false);
            };
            (Scope::read(row)?, usage(row)?)
        };
        if counts.is_object() && counts != &previous {
            scope.update(&tx, &self.rollup, false, &previous, counts)?;
            tx.execute("UPDATE model_usage_request SET usage_json=?,outcome='usage_observed' WHERE ordinal=?",params![counts.to_string(),ordinal])?;
        }
        if let Some((outcome, duration, identity)) = terminal {
            tx.execute("UPDATE model_usage_request SET outcome=?,finished_at=?,duration_s=?,response_json=? WHERE ordinal=?",
                params![outcome,super::now(),duration,identity.to_string(),ordinal])?;
        }
        tx.commit()?;
        Ok(true)
    }
}

impl Ledger {
    pub(super) fn lookup(&self, id: &str, owner: &str) -> Result<Option<Value>> {
        use super::manifest;
        let mut query=self.db.prepare_cached("SELECT logical_call_id,attempt,goal_id,run_id,provider,model,started_at,
          metadata_json,usage_json,response_json,outcome,duration_s FROM model_usage_request
          WHERE manifest_id=? AND session_id=? AND length(metadata_json)<=65536 AND length(response_json)<=65536
          AND coalesce(length(usage_json),0)<=65536")?;
        let mut rows = query.query([id, owner])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let safe = |index| -> Result<String> {
            let raw: String = row.get(index)?;
            Ok(if manifest::identifier(&raw) {
                raw
            } else {
                String::new()
            })
        };
        let provider = safe(4)?;
        let metadata: Value = serde_json::from_str(row.get_ref(7)?.as_str()?)?;
        let raw = serde_json::from_str::<Value>(row.get_ref(9)?.as_str()?)?;
        let mode = if provider == "local" {
            "local"
        } else {
            "cloud"
        };
        let model = manifest::route_name(row.get_ref(5)?.as_str()?, provider == "local");
        let mut route = manifest::identity(&raw);
        route["provider"] = provider.into();
        route["model"] = model.into();
        route["physical_mode"] = mode.into();
        route["selected_mode"] = mode.into();
        if metadata["retry_kind"] == "correction" {
            route["retry_kind"] = "correction".into();
        }
        if let Some(adapter) = metadata["adapter"]
            .as_str()
            .filter(|s| manifest::identifier(s))
        {
            route["adapter"] = adapter.into();
        }
        let mut run = json!({"session_id":owner,"run_id":safe(3)?,"source":manifest::source(field(&metadata,"source")),"work_scope":{}});
        let goal = safe(2)?;
        if !goal.is_empty() {
            run["work_scope"]["goal_id"] = goal.into();
        }
        let category = match field(&metadata, "call_category") {
            "compaction" => "compaction",
            "memory" => "memory",
            _ => "agent",
        };
        let mut usage = Value::Null;
        if let Some(bytes) = row.get::<_, Option<String>>(8)? {
            let raw = serde_json::from_str::<Value>(&bytes)?;
            if raw.is_object() {
                usage = json!({"call_category":category,"provider_reported":raw["provider_reported"]==true,"estimated":raw["estimated"]==true,
                  "reported_fields":COUNTS.iter().filter(|k|reported(&raw,k)!=0).collect::<Vec<_>>()});
                for key in COUNTS {
                    if raw[key].as_f64().is_some_and(|n| (0.0..=1e12).contains(&n)) {
                        usage[key] = raw[key].clone();
                    }
                }
                if let Some(measurement @ ("estimated" | "provider_reported" | "mixed")) =
                    raw["measurement"].as_str()
                {
                    usage["measurement"] = measurement.into();
                }
            }
        }
        let outcome = match row.get_ref(10)?.as_str()? {
            s @ ("pending" | "usage_observed" | "succeeded" | "cancelled" | "superseded"
            | "failed") => s,
            _ => "unknown",
        };
        Ok(Some(
            json!({"type":"model:request_manifest","schema":manifest::SCHEMA,"manifest_id":id,
            "logical_call_id":safe(0)?,"attempt":row.get::<_,i64>(1)?,"captured_at":row.get::<_,f64>(6)?,
            "run":run,"route":route,"call_category":category,"usage":usage,"outcome":outcome,"duration_s":row.get::<_,Option<f64>>(11)?,
            "privacy":manifest::privacy(),"provenance":{"basis":"durable_metadata","usage_available":usage.is_object()}}),
        ))
    }
}

#[test]
fn correction_needs_a_confirmed_finish_of_this_attempt() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut ledger = Ledger::open(&temp.path().canonicalize()?)?;
    let manifest = json!({"manifest_id":"mreq_attempt","logical_call_id":"logical","captured_at":123.0,
        "route":{"provider":"example","model":"example-1","retry_kind":"correction"},"run":{"session_id":"sid","run_id":"run"}});
    let ordinal = ledger.record(&manifest)?.unwrap();
    let disposition = json!({"disposition":"invalid_tools"});
    let finish = Some(("failed", 1.0, &disposition));
    assert!(!ledger.patch(ordinal, "different", &Value::Null, finish)?);
    assert!(ledger.patch(ordinal, "mreq_attempt", &Value::Null, finish)?);
    assert!(!ledger.patch(ordinal, "mreq_attempt", &Value::Null, finish)?);
    assert_eq!(
        ledger.lookup("mreq_attempt", "sid")?.unwrap()["route"]["retry_kind"],
        "correction"
    );
    Ok(())
}
