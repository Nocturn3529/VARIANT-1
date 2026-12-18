mod deletion;
mod receipt;
pub use deletion::DeletionPlan;
pub use receipt::ModelSwitch;

use super::{append, gateway, has_fts, schema, state, trimmed, SessionReader, Snapshot};
use crate::gateway::{bound_sessions, RouteKey};
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_TITLE: &str = "New chat";

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SessionHead {
    pub session_id: String,
    pub conversation_id: String,
    pub branch_id: String,
    pub head_node_id: String,
    pub version: i64,
}

struct Writer {
    db: Connection,
    active: String,
}

#[derive(Clone)]
pub struct SessionStore {
    writer: Arc<Mutex<Writer>>,
    profile: PathBuf,
    conversations: PathBuf,
    peers: PathBuf,
    pub(super) snapshots: PathBuf,
    pub(super) attachment_root: PathBuf,
    pub(super) fts: bool,
}

pub(crate) fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

pub(crate) fn id(prefix: &str) -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow!("no system randomness available"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!("{prefix}_{:032x}", u128::from_be_bytes(bytes)))
}

pub(super) fn fixed_id(prefix: &str, key: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    format!("{prefix}_{}", &digest[..32])
}

pub(super) fn resolve(db: &Connection, sid: &str) -> Result<SessionHead> {
    db.query_row(
        "SELECT b.runtime_chat_id,b.conversation_id,b.branch_id,b.head_node_id,b.version
         FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
         WHERE b.runtime_chat_id=? AND b.runtime_chat_id<>'' AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
        [trimmed(sid)], |row| Ok(SessionHead {
            session_id: row.get(0)?, conversation_id: row.get(1)?, branch_id: row.get(2)?,
            head_node_id: row.get(3)?, version: row.get(4)?,
        }),
    ).optional()?.context("unknown session")
}

fn create(
    writer: &mut Writer,
    title: &str,
    request: &str,
    default: &Value,
    channel: Option<&RouteKey>,
    bound: &[String],
) -> Result<SessionHead> {
    let tx = writer
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let head = insert(&tx, title, request, default, channel)?;
    if channel.is_none() {
        ensure!(
            !bound.contains(&head.session_id) && !gateway::marked(&tx, &head)?,
            "gateway session requires authenticated ingress"
        );
    }
    tx.commit()?;
    if channel.is_none() {
        writer.active.clone_from(&head.session_id);
    }
    Ok(head)
}

fn insert(
    tx: &rusqlite::Transaction<'_>,
    title: &str,
    request: &str,
    default: &Value,
    channel: Option<&RouteKey>,
) -> Result<SessionHead> {
    let request = trimmed(request);
    ensure!(
        request.chars().count() <= 512,
        "request_id exceeds 512 characters"
    );
    let (cid, bid) = if let Some(route) = channel {
        gateway::identity(route)?
    } else if request.is_empty() {
        (id("conv")?, id("branch")?)
    } else {
        let cid = fixed_id("conv", &format!("chat:new\0{request}"));
        let bid = fixed_id("branch", &format!("{cid}\0Main"));
        (cid, bid)
    };
    let prior = tx.query_row(
        "SELECT b.runtime_chat_id FROM conversation c
         LEFT JOIN conversation_branch b ON b.branch_id=c.default_branch_id AND b.conversation_id=c.conversation_id
         WHERE c.conversation_id=?", [&cid], |row| row.get::<_,String>(0),
    ).optional()?;
    let fresh = prior.is_none();
    let sid = if let Some(sid) = prior {
        ensure!(
            channel.is_some() || !request.is_empty(),
            "conversation identity collision"
        );
        sid
    } else {
        let title = if title.is_empty() {
            DEFAULT_TITLE
        } else {
            trimmed(title)
        };
        ensure!(
            !title.is_empty() && !title.contains('\0') && title.chars().count() <= 500,
            "invalid title"
        );
        let sid = format!("chat:{bid}");
        let stamp = now()?;
        tx.execute(
            "INSERT INTO conversation(conversation_id,title,default_branch_id,created_at,updated_at)
             VALUES(?,?,?,?,?)", params![cid, title, bid, stamp, stamp],
        )?;
        tx.execute(
            "INSERT INTO conversation_branch(branch_id,conversation_id,name,runtime_chat_id,
             runtime_thread_id,runtime_run_id,runtime_fork_mode,created_at,updated_at)
             VALUES(?,?,'Main',?,?,?,'fresh',?,?)",
            params![
                bid,
                cid,
                sid,
                format!("conversation:{cid}:branch:{bid}"),
                format!("run:{bid}"),
                stamp,
                stamp
            ],
        )?;
        if let Some(route) = channel {
            gateway::bind(tx, route, stamp)?;
        } else {
            tx.execute(
                "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,operation,actor,created_at)
                 VALUES(?,?,?,'branch.created','system',?)", params![id("reflog")?,cid,bid,stamp],
            )?;
        }
        sid
    };
    let head = resolve(tx, &sid)?;
    if let Some(route) = channel {
        gateway::verify(tx, &head, route)?;
    }
    if fresh && !default.is_null() {
        let record = model_record(default)?;
        state::set(tx, &head, "model_route", &record)?;
    }
    Ok(head)
}

fn fallback(db: &Connection, bound: &[String]) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT b.runtime_chat_id FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
         WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL AND b.runtime_chat_id<>''
         AND b.runtime_chat_id NOT IN (SELECT value FROM json_each(?))
         AND b.conversation_id NOT IN (SELECT conversation_id FROM conversation_reflog
             WHERE actor='gateway' AND operation='branch.created')
         ORDER BY c.archived, c.pinned DESC, max(c.updated_at,b.updated_at) DESC, b.runtime_chat_id LIMIT 1",
        [serde_json::to_string(bound)?], |row| row.get::<_, String>(0),
    ).optional()?)
}

fn canonical_route(raw: &Value) -> Result<Value> {
    let mode = trimmed(raw["mode"].as_str().unwrap_or_default()).to_lowercase();
    ensure!(
        matches!(mode.as_str(), "local" | "cloud"),
        "invalid model route mode"
    );
    for key in ["provider", "model"] {
        ensure!(
            raw.get(key).is_none_or(Value::is_string),
            "invalid model route field"
        );
    }
    let provider: String = trimmed(raw["provider"].as_str().unwrap_or_default())
        .chars()
        .take(80)
        .collect();
    let model = trimmed(raw["model"].as_str().unwrap_or_default());
    let model: String = if mode == "local" {
        model.to_owned()
    } else {
        model.chars().take(300).collect()
    };
    let mut route = json!({"mode":mode,"model":model,"provider":provider});
    let effort: String = trimmed(raw["reasoning_effort"].as_str().unwrap_or_default())
        .to_lowercase()
        .chars()
        .take(24)
        .collect();
    if !effort.is_empty() {
        route["reasoning_effort"] = effort.into();
    }
    if let Some(enabled) = raw["reasoning_enabled"].as_bool() {
        route["reasoning_enabled"] = enabled.into();
    }
    Ok(route)
}

fn model_record(route: &Value) -> Result<Value> {
    let mut record = canonical_route(route)?;
    if record.get("reasoning_effort").is_none() {
        record["reasoning_effort"] = "".into();
    }
    record["updated_at"] = now()?.into();
    Ok(record)
}

impl SessionStore {
    pub fn open(profile: impl AsRef<Path>) -> Result<Self> {
        let profile = profile.as_ref();
        let paths = SessionReader::from_profile(profile);
        let conversations = crate::storage::writer_path(profile, &paths.conversations)?;
        let snapshots = crate::storage::checkpoint_location(profile)?;
        let canonical_profile = profile.canonicalize()?;
        #[cfg(windows)]
        let snapshots =
            canonical_profile.join(snapshots.strip_prefix(std::path::absolute(profile)?)?);
        let db = schema::open(&conversations).context("cannot own conversation store")?;
        let fts = has_fts(&db)?;
        Ok(Self {
            writer: Arc::new(Mutex::new(Writer {
                db,
                active: String::new(),
            })),
            profile: canonical_profile,
            conversations,
            peers: paths.peers,
            snapshots,
            attachment_root: profile.join("attachments/chat"),
            fts,
        })
    }

    pub(super) fn snapshot_writer(&self) -> Result<PathBuf> {
        crate::storage::writer_path(&self.profile, &self.snapshots)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Writer>> {
        self.writer
            .lock()
            .map_err(|_| anyhow!("conversation writer unavailable"))
    }

    pub fn reader(&self) -> SessionReader {
        SessionReader {
            conversations: self.conversations.clone(),
            peers: self.peers.clone(),
            owner: Some(self.clone()),
        }
    }

    fn snapshot<'a>(&'a self, db: &'a Connection) -> Snapshot<'a> {
        Snapshot {
            db,
            peer_path: &self.peers,
            peers: OnceCell::new(),
            fts: self.fts,
        }
    }

    pub(super) fn read<T>(&self, action: impl FnOnce(&Snapshot<'_>) -> Result<T>) -> Result<T> {
        let writer = self.lock()?;
        action(&self.snapshot(&writer.db))
    }

    pub fn create(&self, title: &str, request_id: &str) -> Result<SessionHead> {
        self.create_with_default(title, request_id, &Value::Null)
    }

    pub fn create_with_default(
        &self,
        title: &str,
        request_id: &str,
        route: &Value,
    ) -> Result<SessionHead> {
        let mut writer = self.lock()?;
        let bound = bound_sessions(&self.profile)?;
        create(&mut writer, title, request_id, route, None, &bound)
    }

    pub fn create_gateway(&self, route: &RouteKey, default_route: &Value) -> Result<SessionHead> {
        route.validate()?;
        let mut title = route.adapter.clone();
        title[..1].make_ascii_uppercase();
        title.push_str(": ");
        title.push_str(&route.conversation_id);
        let suffix = route
            .message_thread_id
            .map(|n| format!(" (topic {n})"))
            .unwrap_or_default();
        let title = append::normalized(&title, 120 - suffix.len()) + &suffix;
        let mut writer = self.lock()?;
        create(&mut writer, &title, "", default_route, Some(route), &[])
    }

    pub fn active(&self) -> Result<SessionHead> {
        self.active_with_default(&Value::Null)
    }

    pub fn active_with_default(&self, route: &Value) -> Result<SessionHead> {
        let mut writer = self.lock()?;
        if !writer.active.is_empty() {
            return resolve(&writer.db, &writer.active);
        }
        let bound = bound_sessions(&self.profile)?;
        let sid = fallback(&writer.db, &bound)?;
        match sid {
            Some(sid) => {
                let head = resolve(&writer.db, &sid)?;
                writer.active = sid;
                Ok(head)
            }
            None => create(&mut writer, DEFAULT_TITLE, "", route, None, &bound),
        }
    }

    pub fn select(&self, sid: &str) -> Result<SessionHead> {
        let mut writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        writer.active.clone_from(&head.session_id);
        Ok(head)
    }

    pub fn session_page(
        &self,
        sid: &str,
        select: bool,
        before: Option<&super::HistoryCursor>,
    ) -> Result<Option<super::HistoryPage>> {
        let mut writer = self.lock()?;
        let sid = trimmed(sid);
        ensure!(
            !select || before.is_none(),
            "cannot navigate from a page request"
        );
        let page = self.snapshot(&writer.db).page(sid, before)?;
        if select && page.is_some() {
            writer.active = sid.to_owned();
        }
        Ok(page)
    }

    pub fn head(&self, sid: &str) -> Result<SessionHead> {
        resolve(&self.lock()?.db, sid)
    }

    pub(super) fn gateway_owned(&self, db: &Connection, owner: &SessionHead) -> Result<bool> {
        Ok(gateway::marked(db, owner)?
            || bound_sessions(&self.profile)?.contains(&owner.session_id))
    }

    pub fn list(&self) -> Result<Vec<Value>> {
        self.read(|db| db.summaries())
    }

    pub fn get(&self, sid: &str) -> Result<Option<Value>> {
        self.read(|db| db.session(trimmed(sid)))
    }

    pub fn displayed_turn(&self, first: &str, head: &SessionHead) -> Result<Value> {
        self.read(|db| {
            let mut session = db
                .displayed_session(&head.session_id, Some((first, &head.head_node_id)))?
                .ok_or_else(|| anyhow!("turn session unavailable"))?;
            let messages = session["messages"].take();
            let mut meta = json!({});
            for name in [
                "id",
                "title",
                "created_at",
                "updated_at",
                "archived",
                "pinned",
            ] {
                if let Some(value) = session.get(name) {
                    meta[name] = value.clone();
                }
            }
            Ok(json!({"messages":messages,"meta":meta}))
        })
    }

    pub fn has_ticket(&self, sid: &str, ticket: &str) -> Result<bool> {
        let token = trimmed(ticket);
        if token.is_empty() {
            return Ok(false);
        }
        ensure!(
            token.chars().count() <= 96,
            "ticket_id exceeds 96 characters"
        );
        let writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        append::recorded(&writer.db, &head.branch_id, "ticket_id", token)
    }

    pub fn model_route(&self, sid: &str) -> Result<Option<Value>> {
        let writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        let state = writer
            .db
            .query_row(
                "SELECT branch_id,json_type(state_json),state_json -> '$.model_route'
             FROM conversation_session_state WHERE runtime_chat_id=?",
                [&head.session_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((branch, kind, route)) = state else {
            return Ok(None);
        };
        ensure!(
            branch == head.branch_id && kind == "object",
            "invalid session state"
        );
        route
            .map(|data| canonical_route(&serde_json::from_str(&data)?))
            .transpose()
    }

    pub fn set_model_route(&self, sid: &str, route: &Value) -> Result<()> {
        self.save_model(sid, &model_record(route)?, None)
    }

    fn save_model(&self, sid: &str, record: &Value, evidence: Option<&Value>) -> Result<()> {
        self.mutate(sid, |tx, head| self.write_model(tx, head, record, evidence))
    }

    fn write_model(
        &self,
        tx: &rusqlite::Transaction<'_>,
        head: &SessionHead,
        record: &Value,
        evidence: Option<&Value>,
    ) -> Result<()> {
        ensure!(
            !self.gateway_owned(tx, head)?,
            "gateway settings are pinned"
        );
        let token = evidence
            .map(|data| receipt::sign(&self.profile, head, record, data))
            .transpose()?;
        state::set_model(tx, head, record, token.as_deref())?;
        if let Some(token) = token {
            ensure!(
                state::signed_model(tx, head)?
                    .is_some_and(|(stored, proof)| stored == *record && proof == token),
                "model receipt was not saved"
            );
        } else {
            ensure!(
                state::field(tx, head, "model_route")?.as_ref() == Some(record)
                    && state::field(tx, head, "_checked_model_v1")?.is_none(),
                "model route was not saved"
            );
        }
        Ok(())
    }

    pub fn reserved_custom_providers(&self) -> Result<Vec<String>> {
        self.reserved_providers(false)
    }

    pub fn foundry_in_use(&self) -> Result<bool> {
        Ok(self
            .reserved_providers(true)?
            .iter()
            .any(|id| id == crate::models::foundry::ID))
    }

    fn reserved_providers(&self, include_foundry: bool) -> Result<Vec<String>> {
        self.read(|snapshot| {
            let mut query = snapshot.db.prepare(
                "SELECT b.branch_id IS NOT NULL AND json_valid(s.state_json) AND json_type(s.state_json)='object'
                 AND COALESCE(json_type(s.state_json,'$.context_projection'),'object')='object'
                 AND NOT EXISTS (
                   SELECT 1 FROM json_tree(s.state_json)
                   WHERE key IN ('model_route','context_projection','provider')
                   GROUP BY parent,key HAVING count(*)>1
                 ), s.state_json -> '$.model_route', s.state_json -> '$.context_projection.model_route'
                 FROM conversation_session_state s LEFT JOIN conversation_branch b
                 ON b.branch_id=s.branch_id AND b.runtime_chat_id=s.runtime_chat_id",
            )?;
            let mut rows = query.query([])?;
            let mut reserved = BTreeSet::new();
            while let Some(row) = rows.next()? {
                ensure!(row.get::<_, bool>(0)?, "invalid session metadata");
                for index in [1, 2] {
                    let Some(raw) = row.get::<_, Option<String>>(index)? else {
                        continue;
                    };
                    let route: Value = serde_json::from_str(&raw)?;
                    ensure!(
                        route.is_object() && route.get("provider").is_none_or(Value::is_string),
                        "invalid persisted provider"
                    );
                    if index == 1 {
                        canonical_route(&route)?;
                    }
                    let provider = trimmed(route["provider"].as_str().unwrap_or_default()).to_lowercase();
                    if include_foundry && crate::models::foundry::named(&provider) {
                        reserved.insert(crate::models::foundry::ID.to_owned());
                    } else if provider.starts_with("custom-") {
                        ensure!(
                            provider.chars().count() <= 80 && !provider.chars().any(char::is_control),
                            "invalid persisted custom provider"
                        );
                        reserved.insert(provider);
                    }
                }
            }
            Ok(reserved.into_iter().collect())
        })
    }

    pub(super) fn mutate<T>(
        &self,
        sid: &str,
        action: impl FnOnce(&rusqlite::Transaction<'_>, &SessionHead) -> Result<T>,
    ) -> Result<T> {
        let mut writer = self.lock()?;
        let tx = writer
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head = resolve(&tx, sid)?;
        let result = action(&tx, &head)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn append(&self, expected: &SessionHead, messages: &[Value]) -> Result<SessionHead> {
        self.change_head(expected, |tx| {
            append::segment(tx, expected, messages, self.fts)
        })
    }

    pub fn complete_reply(
        &self,
        expected: &SessionHead,
        ticket: &str,
        reply: &Value,
    ) -> Result<SessionHead> {
        self.change_head(expected, |tx| {
            append::complete(tx, expected, ticket, reply, None, self.fts)
        })
    }

    pub(super) fn change_head(
        &self,
        expected: &SessionHead,
        action: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<()>,
    ) -> Result<SessionHead> {
        self.mutate(&expected.session_id, |tx, head| {
            ensure!(head == expected, "session head changed");
            ensure!(
                !self.gateway_owned(tx, head)?,
                "gateway session requires authenticated ingress"
            );
            action(tx)?;
            resolve(tx, &expected.session_id)
        })
    }
}
