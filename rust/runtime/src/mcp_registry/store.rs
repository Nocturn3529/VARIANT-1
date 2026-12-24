use super::{canonical, digest, spec, McpRegistry};
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, Row, TransactionBehavior};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_kernel_supervisor::bridge::parse_payload;

pub(super) const MAX_SERVERS: usize = 512;
const MAX_SUBSCRIPTIONS: usize = 1024;
const WRAPPED: &str = "variant1_credential_refs_v1";
const COLUMNS: &str =
    "SELECT server_id,spec_json,enabled,generation,capability_revision,status FROM mcp_server_v2";

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

pub(super) struct Server {
    pub id: String,
    pub spec: Option<Value>,
    enabled: bool,
    generation: u64,
    revision: u64,
    status: String,
}

/// A disabled or removed server can retain its generation. A review must
/// also cover the registration state from which the user chose to proceed.
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct RegistrationStamp {
    generation: u64,
    revision: u64,
    enabled: bool,
    status: String,
}

impl RegistrationStamp {
    fn of(current: Option<&Server>) -> Self {
        current.map_or_else(Self::default, |row| Self {
            generation: row.generation,
            revision: row.revision,
            enabled: row.enabled,
            status: row.status.clone(),
        })
    }
}

impl Server {
    fn decode(row: &Row<'_>) -> Result<Self> {
        let id: String = row.get(0)?;
        spec::identifier(&id)?;
        let raw = row.get_ref(1)?.as_bytes()?;
        let spec = if raw.len() <= spec::MAX_SPEC + 128 {
            parse_payload(raw).ok().and_then(|v| {
                let selected = if v["transport"] == WRAPPED {
                    if v.as_object()?.len() != 2 || !v["spec"]["credential_refs"].is_object() {
                        return None;
                    }
                    &v["spec"]
                } else {
                    &v
                };
                spec::validate_spec(&id, selected).ok()
            })
        } else {
            None
        };
        let status: String = row.get(5)?;
        ensure!(
            matches!(
                status.as_str(),
                "configured"
                    | "connecting"
                    | "connected"
                    | "disconnected"
                    | "cleanup_pending"
                    | "error"
                    | "removed"
            ),
            "invalid MCP registration status"
        );
        let generation = row.get(3)?;
        ensure!(generation > 0, "invalid MCP generation");
        let enabled = match row.get::<_, i64>(2)? {
            1 => true,
            0 => false,
            _ => anyhow::bail!("invalid MCP registration flag"),
        };
        Ok(Self {
            id,
            spec,
            enabled,
            generation,
            revision: row.get(4)?,
            status,
        })
    }

    pub(super) fn row(&self) -> Result<Value> {
        let spec = self
            .spec
            .as_ref()
            .context("MCP configuration requires review")?;
        ensure!(
            self.enabled && self.status != "removed",
            "MCP registration unavailable"
        );
        Ok(
            json!({"id":self.id,"transport":spec["transport"],"descriptor_digest":digest(spec)?,
            "registry_generation":self.generation}),
        )
    }

    fn public(&self) -> Value {
        let mut row = json!({"server_id":self.id,"generation":self.generation,
            "capability_revision":self.revision,"status":self.status});
        if let Some(spec) = &self.spec {
            row["spec"] = json!({"transport":spec["transport"]});
        } else {
            row["spec"] = json!({});
            row["status"] = "error".into();
            row["configuration_required"] = true.into();
        }
        row
    }
}

fn find(db: &Connection, id: &str) -> Result<Option<Server>> {
    let mut query = db.prepare_cached(&format!("{COLUMNS} WHERE server_id=?1"))?;
    let mut cursor = query.query([id])?;
    cursor.next()?.map(Server::decode).transpose()
}

fn check_capacity(
    db: &Connection,
    id: &str,
    chat: Option<&str>,
    uri: &str,
    hash: &str,
) -> Result<()> {
    let count: usize = if let Some(chat) = chat {
        db.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM mcp_chat_subscription_v2
             WHERE server_id=?1 AND uri<>?2 AND chat_id=?3 AND active=1 AND descriptor_digest=?4
             LIMIT ?5)",
            params![id, uri, chat, hash, MAX_SUBSCRIPTIONS],
            |row| row.get(0),
        )?
    } else {
        db.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM mcp_subscription_v2
             WHERE server_id=?1 AND uri<>?2 AND active=1 LIMIT ?3)",
            params![id, uri, MAX_SUBSCRIPTIONS],
            |row| row.get(0),
        )?
    };
    ensure!(count < MAX_SUBSCRIPTIONS, "MCP subscription limit reached");
    Ok(())
}

fn clear_subscriptions(db: &Connection, id: &str, at: f64) -> Result<()> {
    db.execute("UPDATE mcp_chat_subscription_v2 SET active=0,updated_at=?2 WHERE server_id=?1 AND active=1",params![id,at])?;
    db.execute(
        "UPDATE mcp_subscription_v2 SET active=0,updated_at=?2 WHERE server_id=?1 AND active=1",
        params![id, at],
    )?;
    Ok(())
}

impl McpRegistry {
    pub(crate) fn check_owner(db: &Connection, chat: &str) -> Result<()> {
        let retired: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_retired_chat_v2 WHERE chat_id=?)",
            [chat],
            |r| r.get(0),
        )?;
        ensure!(!retired, "MCP owner retired");
        Ok(())
    }

    pub(super) fn ensure_owner(&self, chat: &str) -> Result<()> {
        self.access(|db| Self::check_owner(db, chat))
    }

    pub(crate) fn retire_chat(&self, chat: &str) -> Result<()> {
        super::chat_scope(chat)?;
        ensure!(!chat.is_empty(), "MCP chat required");
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO mcp_retired_chat_v2(chat_id,retired_at) VALUES(?,?)",
                params![chat, now()?],
            )?;
            db.execute(
                "DELETE FROM mcp_chat_subscription_v2 WHERE chat_id=?",
                [chat],
            )?;
            Ok(())
        })
    }

    pub(crate) fn preflight_subscription(
        db: &Connection,
        config: &Value,
        chat: &str,
        uri: &str,
    ) -> Result<()> {
        super::chat_scope(chat)?;
        ensure!(!chat.is_empty(), "MCP subscriptions require a chat");
        check_capacity(
            db,
            super::field(config, "id")?,
            Some(chat),
            uri,
            super::field(config, "descriptor_digest")?,
        )
    }

    fn access<T>(&self, query: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut db = self
            .db
            .lock()
            .map_err(|_| anyhow!("MCP registry unavailable"))?;
        query(&mut db).map_err(|e| {
            if e.is::<rusqlite::Error>() {
                anyhow!("MCP registry operation failed")
            } else {
                e
            }
        })
    }

    fn write<T>(&self, query: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.access(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = query(&tx)?;
            tx.commit()?;
            Ok(out)
        })
    }

    pub(crate) fn write_receipt<T>(
        &self,
        expected: Option<&Value>,
        query: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.write(|db| {
            if let Some(row) = expected {
                let server =
                    find(db, super::field(row, "id")?)?.context("MCP server unavailable")?;
                ensure!(
                    server.status == "connected" && server.row()? == *row,
                    "MCP registration changed"
                );
            }
            query(db)
        })
    }

    pub(super) fn enabled(&self) -> Result<Vec<Server>> {
        self.access(|db| {
            let mut statement = db.prepare_cached(&format!(
                "{COLUMNS} WHERE enabled=1 AND status!='removed' ORDER BY server_id LIMIT ?1"
            ))?;
            let mut rows = statement.query([MAX_SERVERS + 1])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                ensure!(result.len() < MAX_SERVERS, "MCP registry capacity exceeded");
                result.push(Server::decode(row)?);
            }
            Ok(result)
        })
    }

    pub(super) fn find_enabled(&self, id: &str) -> Result<Server> {
        self.access(|db| find(db, id))?
            .filter(|s| s.enabled && s.status != "removed")
            .context("MCP registration unavailable")
    }

    pub(super) fn direct_exists(&self, id: &str) -> Result<bool> {
        self.access(|db|Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_server_v2 WHERE server_id=?1 AND enabled=1 AND status!='removed')",
            [id],|row|row.get(0),
        )?))
    }

    pub fn configured(&self) -> Result<Vec<Value>> {
        Ok(self.enabled()?.iter().map(Server::public).collect())
    }

    pub(crate) fn reserve(
        &self,
        id: &str,
        spec: Option<&Value>,
        expected: Option<&str>,
        reviewed: Option<&RegistrationStamp>,
    ) -> Result<Value> {
        let spec = spec.map(|raw| spec::validate_spec(id, raw)).transpose()?;
        spec::identifier(id)?;
        self.write(|db| {
            let previous = find(db, id)?;
            ensure!(
                reviewed.is_none_or(|stamp| *stamp == RegistrationStamp::of(previous.as_ref())),
                "MCP registration changed"
            );
            let selected = match spec {
                Some(value) => value,
                None => previous
                    .as_ref()
                    .filter(|s| s.status != "removed")
                    .context("MCP registration unavailable")?
                    .spec
                    .clone()
                    .context("MCP configuration requires review")?,
            };
            if let Some(expected) = expected {
                ensure!(digest(&selected)? == expected, "MCP configuration changed");
            }
            if !previous.as_ref().is_some_and(|s| s.enabled) {
                let count: usize = db.query_row(
                    "SELECT count(*) FROM mcp_server_v2 WHERE enabled=1",
                    [],
                    |row| row.get(0),
                )?;
                ensure!(count < MAX_SERVERS, "MCP registry capacity exceeded");
            }
            let at = now()?;
            let generation = previous.as_ref().map_or(0, |s| s.generation) + 1;
            ensure!(
                i64::try_from(generation).is_ok(),
                "MCP generation exhausted"
            );
            if !previous
                .as_ref()
                .is_some_and(|s| s.status != "removed" && s.spec.as_ref() == Some(&selected))
            {
                clear_subscriptions(db, id, at)?;
            }
            let payload = if selected.get("credential_refs").is_some() {
                json!({"transport": WRAPPED, "spec": selected})
            } else {
                selected.clone()
            };
            let encoded = String::from_utf8(canonical(payload)?)?;
            db.execute(
                "INSERT INTO mcp_server_v2(server_id,spec_json,enabled,generation,
                    capability_revision,status,updated_at) VALUES(?1,?2,1,?3,0,'connecting',?4)
                 ON CONFLICT(server_id) DO UPDATE SET spec_json=excluded.spec_json,enabled=1,
                    generation=excluded.generation,capability_revision=0,
                    status='connecting',updated_at=excluded.updated_at",
                params![id, encoded, generation, at],
            )?;
            Server {
                id: id.to_owned(),
                spec: Some(selected),
                enabled: true,
                generation,
                revision: 0,
                status: "connecting".into(),
            }
            .row()
        })
    }

    pub fn connect(&self, id: &str, spec: &Value) -> Result<Value> {
        self.reserve(id, Some(spec), None, None)
    }

    pub fn reconnect(&self, id: &str) -> Result<Value> {
        self.reserve(id, None, None, None)
    }

    pub fn registration_stamp(&self, id: &str) -> Result<RegistrationStamp> {
        spec::identifier(id)?;
        self.access(|db| Ok(RegistrationStamp::of(find(db, id)?.as_ref())))
    }

    pub fn stored_spec_digest(&self, id: &str) -> Result<String> {
        spec::identifier(id)?;
        let spec = self
            .access(|db| find(db, id))?
            .filter(|s| s.status != "removed")
            .and_then(|s| s.spec)
            .context("MCP registration unavailable")?;
        digest(&spec)
    }

    pub fn reconnect_checked(&self, id: &str, expected_digest: &str) -> Result<Value> {
        self.reserve(id, None, Some(expected_digest), None)
    }

    pub fn update(
        &self,
        id: &str,
        generation: u64,
        capability_revision: u64,
        status: &str,
    ) -> Result<()> {
        spec::identifier(id)?;
        ensure!(
            matches!(
                status,
                "connected" | "disconnected" | "error" | "cleanup_pending"
            ),
            "invalid MCP status"
        );
        self.write(|db| {
            let old = find(db, id)?.context("MCP registration unavailable")?;
            ensure!(
                old.enabled
                    && old.generation == generation
                    && old.spec.is_some()
                    && capability_revision >= old.revision
                    && (matches!(
                        old.status.as_str(),
                        "connecting" | "connected" | "configured"
                    ) || old.status == "cleanup_pending" && status == "disconnected"),
                "stale MCP registration"
            );
            let changed = db.execute(
                "UPDATE mcp_server_v2 SET capability_revision=?3,status=?4,updated_at=?5
                WHERE server_id=?1 AND generation=?2 AND enabled=1 AND capability_revision<=?3",
                params![id, generation, capability_revision, status, now()?],
            )?;
            ensure!(changed == 1, "stale MCP registration");
            Ok(())
        })
    }

    fn stop(&self, id: &str, generation: Option<u64>, disable: bool, remove: bool) -> Result<bool> {
        spec::identifier(id)?;
        self.write(|db| {
            let Some(old) = find(db, id)? else {
                ensure!(generation.is_none(), "stale MCP registration");
                return Ok(false);
            };
            ensure!(
                generation.is_none_or(|n| n == old.generation && old.enabled),
                "stale MCP registration"
            );
            if old.status == "removed" {
                return Ok(false);
            }
            let enabled = !disable && old.enabled && !remove;
            let status = if remove { "removed" } else { "disconnected" };
            let revision =
                old.revision + u64::from(matches!(old.status.as_str(), "connected" | "connecting"));
            let at = now()?;
            ensure!(
                old.spec.is_some() || remove,
                "MCP configuration requires review"
            );
            let changed = db.execute(
                "UPDATE mcp_server_v2 SET enabled=?3,status=?4,capability_revision=?5,updated_at=?6,
                    spec_json=CASE WHEN ?7 THEN '{}' ELSE spec_json END
                 WHERE server_id=?1 AND generation=?2",
                params![id, old.generation, enabled, status, revision, at, remove],
            )?;
            ensure!(changed == 1, "stale MCP registration");
            if remove {
                clear_subscriptions(db, id, at)?;
            }
            Ok(true)
        })
    }

    pub fn disconnect(&self, id: &str, disable: bool) -> Result<()> {
        self.stop(id, None, disable, false).map(drop)
    }

    pub fn disconnect_generation(&self, id: &str, generation: u64, disable: bool) -> Result<()> {
        self.stop(id, Some(generation), disable, false).map(drop)
    }

    pub fn remove(&self, id: &str) -> Result<bool> {
        self.stop(id, None, true, true)
    }

    pub fn subscribe(&self, id: &str, generation: u64, uri: &str, active: bool) -> Result<()> {
        self.change_subscription(id, generation, None, uri, active)
    }

    pub fn subscribe_for(
        &self,
        id: &str,
        generation: u64,
        chat: &str,
        uri: &str,
        active: bool,
    ) -> Result<()> {
        super::chat_scope(chat)?;
        ensure!(!chat.is_empty(), "MCP subscriptions require a chat");
        self.change_subscription(id, generation, Some(chat), uri, active)
    }

    fn change_subscription(
        &self,
        id: &str,
        generation: u64,
        chat: Option<&str>,
        uri: &str,
        active: bool,
    ) -> Result<()> {
        spec::identifier(id)?;
        spec::resource(uri)?;
        self.write(|db| {
            let old = find(db, id)?.context("MCP registration unavailable")?;
            ensure!(
                old.generation == generation
                    && old.enabled
                    && old.spec.is_some()
                    && old.status == "connected",
                "stale MCP registration"
            );
            let at = now()?;
            if !active {
                if let Some(chat) = chat {
                    db.execute(
                        "UPDATE mcp_chat_subscription_v2 SET active=0,updated_at=?4
                        WHERE server_id=?1 AND chat_id=?2 AND uri=?3",
                        params![id, chat, uri, at],
                    )?;
                } else {
                    db.execute(
                        "UPDATE mcp_subscription_v2 SET active=0,updated_at=?3
                        WHERE server_id=?1 AND uri=?2",
                        params![id, uri, at],
                    )?;
                }
                return Ok(());
            }
            let hash = digest(old.spec.as_ref().context("MCP configuration unavailable")?)?;
            check_capacity(db, id, chat, uri, &hash)?;
            if let Some(chat) = chat {
                db.execute(
                    "INSERT INTO mcp_chat_subscription_v2(server_id,chat_id,uri,active,updated_at,descriptor_digest)
                    VALUES(?1,?2,?3,1,?4,?5) ON CONFLICT(server_id,chat_id,uri) DO UPDATE SET
                    active=1,updated_at=excluded.updated_at,descriptor_digest=excluded.descriptor_digest",
                    params![id, chat, uri, at, hash],
                )?;
            } else {
                db.execute(
                    "INSERT INTO mcp_subscription_v2(server_id,uri,active,updated_at)
                    VALUES(?1,?2,1,?3) ON CONFLICT(server_id,uri) DO UPDATE SET
                    active=1,updated_at=excluded.updated_at",
                    params![id, uri, at],
                )?;
            }
            Ok(())
        })
    }

    pub fn subscriptions(&self, id: &str) -> Result<Vec<String>> {
        self.active_subscriptions(id, None)
    }

    pub fn subscriptions_for(&self, id: &str, chat: &str) -> Result<Vec<String>> {
        super::chat_scope(chat)?;
        ensure!(!chat.is_empty(), "MCP subscriptions require a chat");
        self.active_subscriptions(id, Some(chat))
    }

    fn active_subscriptions(&self, id: &str, chat: Option<&str>) -> Result<Vec<String>> {
        spec::identifier(id)?;
        self.access(|db| {
            let tx = db.transaction()?;
            let Some(snapshot) = find(&tx, id)?.filter(|s| s.enabled && s.status != "removed")
            else {
                return Ok(vec![]);
            };
            let hash = digest(
                snapshot
                    .spec
                    .as_ref()
                    .context("MCP configuration unavailable")?,
            )?;
            let query = if chat.is_some() {
                "SELECT uri FROM mcp_chat_subscription_v2 WHERE server_id=?1
                 AND chat_id=?3 AND descriptor_digest=?4 AND active=1 ORDER BY uri LIMIT ?2"
            } else {
                "SELECT uri FROM mcp_subscription_v2 WHERE server_id=?1
                 AND active=1 ORDER BY uri LIMIT ?2"
            };
            let mut query = tx.prepare_cached(query)?;
            let mut cursor = match chat {
                Some(chat) => query.query(params![id, MAX_SUBSCRIPTIONS + 1, chat, hash])?,
                None => query.query(params![id, MAX_SUBSCRIPTIONS + 1])?,
            };
            let mut rows = Vec::new();
            while let Some(row) = cursor.next()? {
                let uri = row.get_ref(0)?.as_str()?;
                spec::resource(uri)?;
                ensure!(
                    rows.len() < MAX_SUBSCRIPTIONS,
                    "MCP subscription limit reached"
                );
                rows.push(uri.to_owned());
            }
            Ok(rows)
        })
    }
}

#[test]
fn registration_review_expires_on_disable_or_removal_even_without_a_new_generation() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let registry = McpRegistry::open(profile.path())?;
    let other = McpRegistry::open(profile.path())?;
    let spec = json!({"transport":"stdio","command":["fixture"]});
    let hash = spec::spec_digest("demo", &spec)?;
    let missing = registry.registration_stamp("demo")?;
    registry.reserve("demo", Some(&spec), Some(&hash), Some(&missing))?;
    let before_disable = registry.registration_stamp("demo")?;
    other.disconnect("demo", true)?;
    assert!(registry
        .reserve("demo", None, Some(&hash), Some(&before_disable))
        .is_err());
    let before_remove = registry.registration_stamp("demo")?;
    other.remove("demo")?;
    assert!(registry
        .reserve("demo", Some(&spec), Some(&hash), Some(&before_remove))
        .is_err());
    assert!(registry.configured()?.is_empty());
    let current = registry.registration_stamp("demo")?;
    let row = registry.reserve("demo", Some(&spec), Some(&hash), Some(&current))?;
    assert_eq!(row["registry_generation"], 2);
    Ok(())
}
