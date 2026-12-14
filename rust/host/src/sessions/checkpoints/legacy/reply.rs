use super::{
    append, evidence, inspect, latest, live, proof, resolve, state, uncommitted, Evidence,
    SessionHead, SessionStore,
};
use crate::sessions::interactive::Ledger;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

struct Reply {
    notice: Value,
    messages: [Value; 2],
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 160 && id.trim() == id && !id.chars().any(char::is_control)
}

fn admission(
    db: &Connection,
    head: &SessionHead,
    saved: &Evidence,
    text: &proof::Text,
) -> Result<Value> {
    let sid = &head.session_id;
    let run = &saved.run;
    ensure!(live(db, sid, run)?, "saved session unavailable");
    let (ticket,admission,raw,revision):(String,String,String,i64)=db.query_row(
        "SELECT t.ticket_id,t.initial_admission_id,t.proof_json,r.version
         FROM astb_input_ticket t JOIN astb_chat_runtime r ON r.chat_id=t.chat_id
         JOIN chat_thread_ref ref ON ref.chat_id=t.chat_id AND ref.thread_id=t.run_id
         WHERE t.chat_id=?1 AND t.run_id=?2 AND t.delivery='initial'
           AND t.state='transcript_failed' AND t.text='' AND t.error<>'' AND t.source=''
           AND t.submission_fingerprint=?3 AND t.completed_at>=?4 AND t.selected_at<=?4
           AND t.transcript_committed_at IS NOT NULL AND ref.deleted_at IS NULL AND ref.source='chat'
           AND r.graph_revision='chat.ipython.v2' AND r.provider_tool_schema_revision='ipython.portable.v6'
           AND r.mutation_write_enabled=?5 AND r.mutation_authority_revision=?6
           AND length(CAST(t.proof_json AS BLOB))<=2048
           AND NOT EXISTS(SELECT 1 FROM astb_input_ticket other WHERE other.chat_id=t.chat_id
             AND other.ticket_id<>t.ticket_id AND (other.run_id=t.run_id OR
                (other.selected_at>=t.selected_at AND NOT (
                  other.state='rejected' AND other.transcript_committed_at IS NULL AND other.error='launch_failed'
                  AND json_extract(other.proof_json,'$.native_ledger') IS NOT NULL
                  AND json_extract(other.proof_json,'$.run_id') IS other.run_id
                  AND json_extract(other.proof_json,'$.admission_id') IS other.initial_admission_id))))",
        params![sid,run,text.fingerprint,saved.updated,
            saved.graph["session_capabilities"]["mutation_write_enabled"].as_bool(),
            saved.graph["session_capabilities"]["mutation_authority_revision"].as_i64()],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    ensure!(
        valid(run)
            && valid(&admission)
            && valid(&ticket)
            && ticket.len() <= 96
            && serde_json::from_str::<Value>(&raw)?
                == json!({"chat_id":sid,"ticket_id":ticket,
            "terminal_reply_visible":true,"transcript_persisted":false}),
        "unverified admission"
    );
    let mut record = Ledger::verified_legacy_settlement(db, sid, run, &admission)?;
    let route = &saved.graph["model_recovery"]["effective"];
    let receipt = &record["receipt"];
    ensure!(
        record["final_reply"] == saved.graph["output"]["reply"]
            && record["settled_at"]
                .as_f64()
                .is_some_and(|s| s >= saved.updated)
            && receipt["models"] == json!([route["model"]])
            && receipt["routes"] == json!([route["provider"]]),
        "terminal receipt changed"
    );
    record["runtime_version"] = revision.into();
    record["ticket_id"] = ticket.into();
    Ok(record)
}

fn review(
    db: &Connection,
    snapshots: &Path,
    peers: &Path,
    head: &SessionHead,
    challenge: &str,
) -> Result<Option<Reply>> {
    let sid = &head.session_id;
    let saved = inspect(snapshots, |agent| {
        let Some(thread) = latest(agent, sid)? else {
            return Ok(None);
        };
        if !valid(&thread) || !agent.table_exists(None, "agent_snapshots")? {
            return Ok(None);
        }
        evidence(agent, head, &thread)
    })?
    .flatten();
    let Some(saved) = saved else { return Ok(None) };
    let run = &saved.run;
    if !uncommitted(db, head, run, saved.updated)? {
        return Ok(None);
    }
    let text = proof::check(db, head, &saved)?;
    let record = inspect(peers, |runtime| admission(runtime, head, &saved, &text))?
        .context("missing runtime")?;
    let ticket = record["ticket_id"].as_str().context("missing ticket")?;
    let receipt = &record["receipt"];
    ensure!(
        state::field(db, head, "last_run_receipt")?.as_ref() == Some(receipt)
            && !append::recorded(db, &head.branch_id, "ticket_id", ticket)?,
        "ticket or terminal receipt changed"
    );
    let mut proof = Sha256::new();
    serde_json::to_writer(
        &mut proof,
        &(
            "variant1.legacy-reply.v1",
            challenge,
            head,
            &record,
            &saved.snapshot_id,
            &saved.hash,
            &text.fingerprint,
        ),
    )?;
    let checkpoint = format!("{:x}", proof.finalize());
    Ok(Some(Reply {
        notice: json!({"schema":"variant1.reply-recovery.v1","kind":"finish_reply",
            "session_id":sid,"task_id":run,"admission_id":record["admission_id"],
            "ticket_id":ticket,"updated_at":saved.updated,"status":"awaiting_transcript",
            "checkpoint_id":checkpoint,"goal":"Finish saving the existing reply."}),
        messages: [
            json!({"role":"user","text":text.user,"transcript_id":run,"ticket_id":ticket}),
            json!({"role":"assistant","text":record["final_reply"],"run_id":run,
                "mood":saved.graph["output"]["mood"],"receipt":receipt}),
        ],
    }))
}

impl SessionStore {
    pub fn legacy_reply_notice(&self, sid: &str, challenge: &str) -> Result<Option<Value>> {
        self.read(|snapshot| {
            let owner = resolve(snapshot.db, sid)?;
            if self.gateway_owned(snapshot.db, &owner)? {
                return Ok(None);
            }
            Ok(review(
                snapshot.db,
                &self.snapshots,
                snapshot.peer_path,
                &owner,
                challenge,
            )?
            .map(|r| r.notice))
        })
    }

    pub fn finish_legacy_reply(&self, sid: &str, challenge: &str, expected: &Value) -> Result<()> {
        let path = self.reader().peers;
        self.mutate(sid, |tx, head| {
            ensure!(!self.gateway_owned(tx, head)?, "invalid recovery owner");
            let reply = review(tx, &self.snapshots, &path, head, challenge)?
                .context("missing legacy reply")?;
            ensure!(&reply.notice == expected, "legacy reply changed");
            append::segment(tx, head, &reply.messages, self.fts)
        })
    }
}
