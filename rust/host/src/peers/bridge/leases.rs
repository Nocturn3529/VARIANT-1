use super::{
    failure, field,
    identity::{pid_value, Owner},
};
use crate::peers::{discovery::connection, store::tick};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) const LEASE: f64 = 15.0;
pub(super) const LIMIT: usize = 256;

#[derive(Clone)]
pub(super) struct Lease {
    pub owner: Owner,
    pub epoch: i64,
    pub expires: f64,
}

pub(super) fn stale() -> anyhow::Error {
    failure(
        "peer_connection_stale",
        "The MCP request belongs to an earlier or revoked connection epoch",
    )
}

fn conflict() -> anyhow::Error {
    failure(
        "peer_connection_conflict",
        "Peer connection identity conflicts with an earlier registration",
    )
}

fn load(db: &Connection, id: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT * FROM peer_connection WHERE connection_id=?",
            [id],
            connection,
        )
        .optional()?)
}

fn current(db: &Connection, id: &str, now: f64) -> Result<Value> {
    let mut row = load(db, id)?.context("missing connection")?;
    let mut query = db.prepare_cached(
        "SELECT DISTINCT runtime_id FROM peer_connection WHERE peer_id=?
        AND status='conflicted' AND last_seen+lease_seconds>? ORDER BY runtime_id",
    )?;
    let ids = query
        .query_map((field(&row["peer_id"]), now), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    row["conflict_runtime_ids"] = json!(ids);
    Ok(row)
}

fn fence(db: &Connection, id: &str, now: f64, reason: &str) -> Result<()> {
    let mut query = db.prepare_cached(
        "SELECT message_id FROM peer_message WHERE claim_connection_id=?
        AND state IN ('queued','transport_written','observed') ORDER BY sequence",
    )?;
    let ids = query
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for message in ids {
        db.execute("UPDATE peer_message SET state='unknown',claim_adapter='',claim_connection_id='',
            claim_connection_epoch=0,claim_at=NULL,error=?,revision=?,updated_at=? WHERE message_id=?",
            params![reason,tick(db)?,now,message])?;
    }
    Ok(())
}

fn reconcile(db: &Connection, peer: &str, now: f64) -> Result<()> {
    let mut query=db.prepare_cached("SELECT connection_id,status,runtime_id FROM peer_connection
        WHERE peer_id=? AND status IN ('active','conflicted') AND last_seen+lease_seconds>? ORDER BY created_at,connection_id")?;
    let rows = query
        .query_map((peer, now), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let conflict = rows.iter().any(|(_, _, runtime)| runtime != &rows[0].2);
    let status = if conflict { "conflicted" } else { "active" };
    for (id, prior, _) in &rows {
        if prior != status {
            db.execute(
                "UPDATE peer_connection SET status=?,revision=?,updated_at=? WHERE connection_id=?",
                params![status, tick(db)?, now, id],
            )?;
        }
        if conflict {
            fence(
                db,
                id,
                now,
                "external delivery ownership conflicted across live runtime actors",
            )?;
        }
    }
    let endpoint = if rows.is_empty() {
        "disconnected"
    } else if conflict {
        "conflicted"
    } else {
        "connected"
    };
    let changed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM peer_endpoint WHERE peer_id=? AND status!=?)",
        (peer, endpoint),
        |r| r.get(0),
    )?;
    if changed {
        db.execute(
            "UPDATE peer_endpoint SET status=?,revision=?,updated_at=? WHERE peer_id=?",
            params![endpoint, tick(db)?, now, peer],
        )?;
    }
    Ok(())
}

pub(super) fn expire(db: &Connection, now: f64) -> Result<()> {
    let mut query=db.prepare_cached("SELECT connection_id,peer_id FROM peer_connection WHERE harness='grok'
        AND status IN ('active','conflicted') AND last_seen+lease_seconds<=? ORDER BY updated_at,connection_id")?;
    let rows = query
        .query_map([now], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut peers = BTreeSet::new();
    for (id, peer) in rows {
        db.execute("UPDATE peer_connection SET status='expired',closed_at=?,revision=?,updated_at=? WHERE connection_id=?",
            params![now,tick(db)?,now,id])?;
        fence(db, &id, now, "external delivery connection lease expired")?;
        peers.insert(peer);
    }
    for peer in peers {
        reconcile(db, &peer, now)?;
    }
    Ok(())
}

impl Lease {
    fn matches(&self, row: &Value) -> bool {
        row["peer_id"] == self.owner.peer()
            && row["harness"] == "grok"
            && row["native_session_id"] == self.owner.session
            && pid_value(&row["process_id"]) == Some(self.owner.pid)
            && row["process_started_at"].as_f64() == Some(self.owner.start)
            && pid_value(&row["runtime_pid"]) == Some(self.owner.runtime)
            && row["runtime_started_at"].as_f64() == Some(self.owner.launched)
            && row["runtime_id"] == self.owner.id()
            && row["epoch"] == self.epoch
    }

    pub fn register(&self, db: &Connection, id: &str, now: f64, cwd: &str) -> Result<Value> {
        let owner = &self.owner;
        let peer = owner.peer();
        let mapped: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_connection
            WHERE harness='grok' AND native_session_id=?1 AND peer_id!=?2)
            OR EXISTS(SELECT 1 FROM peer_endpoint WHERE peer_id=?2 AND
            (kind!='external_harness' OR external_session_id NOT IN ('',?1)))",
            params![owner.session, peer],
            |r| r.get(0),
        )?;
        ensure!(!mapped, conflict());
        if let Some(prior) = load(db, id)? {
            let epoch = prior["epoch"].as_i64().context("invalid stored epoch")?;
            ensure!(
                prior["harness"] == "grok"
                    && prior["native_session_id"] == owner.session
                    && prior["peer_id"] == peer,
                conflict()
            );
            if matches!(prior["status"].as_str(), Some("closed" | "expired")) && self.epoch <= epoch
            {
                return Ok(json!({"error":{"code":"peer_connection_epoch_expired",
                    "message":"The previous connection lease ended.","next_epoch":epoch.checked_add(1).ok_or_else(stale)?,
                    "commit_state":"not_committed"}}));
            }
            ensure!(self.epoch > epoch || self.matches(&prior), conflict());
            if self.epoch > epoch {
                fence(
                    db,
                    id,
                    now,
                    "external delivery connection epoch was replaced",
                )?;
            }
        }
        db.execute("INSERT INTO peer_endpoint(peer_id,kind,display_name,adapter,external_session_id,status,
            capabilities_json,revision,created_at,updated_at) VALUES(?1,'external_harness','Grok Build',
            'mcp-peer-bridge',?2,'disconnected',?3,?4,?5,?5)
            ON CONFLICT(peer_id) DO UPDATE SET display_name=excluded.display_name,adapter=excluded.adapter,
            external_session_id=excluded.external_session_id,terminal_id='',process_id='',process_generation=0,
            connection_epoch=0,capabilities_json=excluded.capabilities_json,revision=excluded.revision,updated_at=excluded.updated_at",
            params![peer,owner.session,json!({"structured_replies":true,"live_ingress":false,
                "automatic_wake_available":false,"busy_message_queueing":false,"native_agent_origin":false}).to_string(),tick(db)?,now])?;
        db.execute("INSERT INTO peer_connection(connection_id,harness,native_session_id,peer_id,process_id,
            process_started_at,runtime_id,runtime_pid,runtime_started_at,epoch,status,last_seen,lease_seconds,
            metadata_json,revision,created_at,updated_at) VALUES(?1,'grok',?2,?3,?4,?5,?6,?7,?8,?9,'active',?10,?11,?12,?13,?10,?10)
            ON CONFLICT(connection_id) DO UPDATE SET process_id=excluded.process_id,process_started_at=excluded.process_started_at,
            runtime_id=excluded.runtime_id,runtime_pid=excluded.runtime_pid,runtime_started_at=excluded.runtime_started_at,
            epoch=excluded.epoch,status='active',last_seen=excluded.last_seen,lease_seconds=excluded.lease_seconds,
            metadata_json=excluded.metadata_json,revision=excluded.revision,updated_at=excluded.updated_at,closed_at=NULL",
            params![id,owner.session,peer,owner.pid.to_string(),owner.start,owner.id(),owner.runtime.to_string(),
                owner.launched,self.epoch,now,LEASE,json!({"cwd":cwd,"leader_socket":"","delivery_mode":"inbox",
                "automatic_wake_available":false}).to_string(),tick(db)?])?;
        reconcile(db, &peer, now)?;
        current(db, id, now)
    }

    pub(super) fn checked(&self, db: &Connection, id: &str, now: f64) -> Result<Value> {
        let row = load(db, id)?.ok_or_else(stale)?;
        let authorized: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_endpoint WHERE peer_id=? AND kind='external_harness'
             AND adapter='mcp-peer-bridge' AND external_session_id=? AND status IN ('connected','conflicted'))",
            params![self.owner.peer(), self.owner.session], |r| r.get(0)
        )?;
        ensure!(
            authorized
                && self.matches(&row)
                && matches!(row["status"].as_str(), Some("active" | "conflicted"))
                && row["last_seen"].as_f64().is_some_and(|t| t + LEASE > now)
                && row["lease_seconds"].as_f64() == Some(LEASE),
            stale()
        );
        Ok(row)
    }

    pub fn touch(&self, db: &Connection, id: &str, now: f64) -> Result<Value> {
        self.checked(db, id, now)?;
        db.execute(
            "UPDATE peer_connection SET last_seen=?,updated_at=? WHERE connection_id=? AND epoch=?",
            params![now, now, id, self.epoch],
        )?;
        reconcile(db, &self.owner.peer(), now)?;
        current(db, id, now)
    }

    pub fn close(&self, db: &Connection, id: &str, now: f64) -> Result<Value> {
        let mut row = self.checked(db, id, now)?;
        row["metadata"]["close_reason"] = "MCP process closed".into();
        db.execute("UPDATE peer_connection SET status='closed',metadata_json=?,closed_at=?,revision=?,updated_at=?
            WHERE connection_id=? AND epoch=?",params![row["metadata"].to_string(),now,tick(db)?,now,id,self.epoch])?;
        fence(
            db,
            id,
            now,
            "external delivery connection closed: MCP process closed",
        )?;
        reconcile(db, &self.owner.peer(), now)?;
        current(db, id, now)
    }
}
