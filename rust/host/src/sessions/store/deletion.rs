use super::{
    fallback, gateway, id, insert, now, resolve, trimmed, SessionHead, SessionStore, DEFAULT_TITLE,
};
use crate::gateway::bound_sessions;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::Value;
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletionPlan {
    pub owners: Vec<String>,
    pub title: String,
    path: PathBuf,
    profile: PathBuf,
    target: SessionHead,
    default_branch: String,
    conversation_version: i64,
    heads: Vec<SessionHead>,
    state_versions: Vec<Option<i64>>,
}

const CLEANUP: &str = "CREATE TABLE IF NOT EXISTS conversation_owner_cleanup(
    runtime_chat_id TEXT PRIMARY KEY NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversation(conversation_id),
    branch_id TEXT NOT NULL UNIQUE REFERENCES conversation_branch(branch_id),
    tombstoned_at REAL NOT NULL
)";

fn eligible(owner: &str) -> bool {
    !owner.is_empty()
        && trimmed(owner) == owner
        && owner.chars().count() <= 256
        && !owner.chars().any(char::is_control)
        && !owner.starts_with("worker:")
        && !owner.starts_with("childchat_")
}

fn plan(
    db: &Connection,
    store: &SessionStore,
    sid: &str,
    bound: &[String],
) -> Result<DeletionPlan> {
    ensure!(eligible(sid), "invalid deletion target");
    let target = resolve(db, sid)?;
    ensure!(
        target.session_id == sid && !gateway::marked(db, &target)?,
        "invalid deletion target"
    );
    let (default_branch, conversation_version, title): (String, i64, String) = db.query_row(
        "SELECT c.default_branch_id,c.version,c.title FROM conversation c
         JOIN conversation_branch b ON b.conversation_id=c.conversation_id AND b.branch_id=c.default_branch_id
         WHERE c.conversation_id=? AND c.tombstoned_at IS NULL AND b.tombstoned_at IS NULL",
        [&target.conversation_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let heads = if target.branch_id == default_branch {
        let mut query = db.prepare_cached(
            "SELECT runtime_chat_id,branch_id,head_node_id,version FROM conversation_branch
             WHERE conversation_id=? AND tombstoned_at IS NULL ORDER BY created_at,branch_id",
        )?;
        let rows = query.query_map([&target.conversation_id], |row| {
            Ok(SessionHead {
                session_id: row.get(0)?,
                branch_id: row.get(1)?,
                head_node_id: row.get(2)?,
                version: row.get(3)?,
                conversation_id: target.conversation_id.clone(),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        vec![target.clone()]
    };
    let owners: Vec<_> = heads.iter().map(|head| head.session_id.clone()).collect();
    let affected: HashSet<_> = owners.iter().collect();
    ensure!(
        heads.contains(&target)
            && owners.iter().all(|id| eligible(id))
            && affected.len() == owners.len(),
        "invalid conversation owner set"
    );
    ensure!(
        !bound.iter().any(|id| affected.contains(id)),
        "gateway session is bound"
    );
    let mut state = db.prepare_cached(
        "SELECT max(version) FROM conversation_session_state WHERE runtime_chat_id=?1 AND branch_id=?2"
    )?;
    let state_versions = heads
        .iter()
        .map(|head| state.query_row(params![head.session_id, head.branch_id], |row| row.get(0)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(DeletionPlan {
        owners,
        title,
        state_versions,
        path: store.conversations.clone(),
        profile: store.profile.clone(),
        target,
        default_branch,
        conversation_version,
        heads,
    })
}

impl DeletionPlan {
    pub fn whole_conversation(&self) -> bool {
        self.target.branch_id == self.default_branch
    }

    fn commit(&self, db: &Connection) -> Result<()> {
        let stamp = now()?;
        let target = &self.target;
        if self.whole_conversation() {
            let changed = db.execute(
                "UPDATE conversation SET tombstoned_at=?1,updated_at=?1,version=version+1
                 WHERE conversation_id=?2 AND version=?3 AND tombstoned_at IS NULL",
                params![stamp, target.conversation_id, self.conversation_version],
            )?;
            ensure!(changed == 1, "stale_deletion_plan");
            let hidden = db.execute(
                "UPDATE conversation_branch SET tombstoned_at=?1,updated_at=?1,version=version+1
                 WHERE conversation_id=?2 AND tombstoned_at IS NULL",
                params![stamp, target.conversation_id],
            )?;
            ensure!(hidden == self.heads.len(), "stale_deletion_plan");
        } else {
            let changed = db.execute(
                "UPDATE conversation_branch SET tombstoned_at=?1,updated_at=?1,version=version+1
                 WHERE conversation_id=?2 AND branch_id=?3 AND version=?4 AND runtime_chat_id=?5 AND tombstoned_at IS NULL",
                params![stamp, target.conversation_id, target.branch_id, target.version, target.session_id],
            )?;
            ensure!(changed == 1, "stale_deletion_plan");
            db.execute(
                "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,old_head_node_id,
                 new_head_node_id,operation,actor,created_at) VALUES(?1,?2,?3,?4,?4,'branch.tombstoned','user',?5)",
                params![id("reflog")?, target.conversation_id, target.branch_id, target.head_node_id, stamp],
            )?;
        }
        db.execute_batch(CLEANUP)?;
        let mut post = db.prepare_cached(
            "INSERT INTO conversation_owner_cleanup(runtime_chat_id,conversation_id,branch_id,tombstoned_at)
             VALUES(?,?,?,?)",
        )?;
        for head in &self.heads {
            ensure!(
                post.execute(params![
                    head.session_id,
                    head.conversation_id,
                    head.branch_id,
                    stamp
                ])? == 1,
                "missing deletion record"
            );
        }
        Ok(())
    }
}

fn pending(db: &Connection) -> Result<Vec<String>> {
    if !db.table_exists(None, "conversation_owner_cleanup")? {
        return Ok(vec![]);
    }
    let mut statement = db.prepare_cached(
        "SELECT p.runtime_chat_id,b.branch_id FROM conversation_owner_cleanup p
         LEFT JOIN conversation_branch b ON b.branch_id=p.branch_id AND b.conversation_id=p.conversation_id
             AND b.runtime_chat_id=p.runtime_chat_id AND b.tombstoned_at=p.tombstoned_at
             AND NOT EXISTS(SELECT 1 FROM conversation_reflog g WHERE g.conversation_id=p.conversation_id
                            AND g.actor='gateway' AND g.operation='branch.created')
         ORDER BY p.tombstoned_at,b.created_at,p.branch_id",
    )?;
    let mut rows = statement.query([])?;
    let mut cleaned = Vec::new();
    while let Some(row) = rows.next()? {
        let chat = row.get::<_, String>(0)?;
        ensure!(
            eligible(&chat) && row.get::<_, Option<String>>(1)?.is_some(),
            "unverified deletion record"
        );
        cleaned.push(chat);
    }
    Ok(cleaned)
}

impl SessionStore {
    pub fn deletion_plan(&self, sid: &str) -> Result<DeletionPlan> {
        self.read(|snapshot| plan(snapshot.db, self, sid, &bound_sessions(&self.profile)?))
    }

    pub fn tombstone(&self, expected: &DeletionPlan) -> Result<String> {
        self.tombstone_with_default(expected, &Value::Null)
    }

    pub fn tombstone_with_default(&self, expected: &DeletionPlan, route: &Value) -> Result<String> {
        self.checked_tombstone(expected, route, |_| Ok(()))
            .map(|(selected, ())| selected)
    }

    pub fn checked_tombstone<T>(
        &self,
        expected: &DeletionPlan,
        route: &Value,
        authorize: impl FnOnce(&str) -> Result<T>,
    ) -> Result<(String, T)> {
        let mut writer = self.lock()?;
        let active = writer.active.clone();
        let tx = writer
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bound = bound_sessions(&self.profile)?;
        let actual = plan(&tx, self, &expected.target.session_id, &bound)?;
        ensure!(&actual == expected, "stale_deletion_plan");
        actual.commit(&tx)?;
        let selected = if active.is_empty() || actual.owners.contains(&active) {
            match fallback(&tx, &bound)? {
                Some(id) => resolve(&tx, &id)?.session_id,
                None => insert(&tx, DEFAULT_TITLE, "", route, None)?.session_id,
            }
        } else {
            resolve(&tx, &active)?.session_id
        };
        let guard = authorize(&selected)?;
        tx.commit()?;
        writer.active.clone_from(&selected);
        Ok((selected, guard))
    }

    pub fn pending_tombstones(&self) -> Result<Vec<String>> {
        self.read(|snapshot| pending(snapshot.db))
    }

    pub fn ack_tombstones(&self, owners: &[String]) -> Result<()> {
        if owners.is_empty() {
            return Ok(());
        }
        let mut writer = self.lock()?;
        let tx = writer
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut available = pending(&tx)?.into_iter().collect::<HashSet<_>>();
        for owner in owners {
            available
                .take(owner)
                .context("cleanup owner is not pending")?;
            let count = tx.execute(
                "DELETE FROM conversation_owner_cleanup WHERE runtime_chat_id=?",
                [owner],
            )?;
            ensure!(count == 1, "cleanup record changed");
        }
        tx.commit()?;
        Ok(())
    }
}
