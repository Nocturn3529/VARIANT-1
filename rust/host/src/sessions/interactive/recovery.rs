use super::super::{display, receipts, state, store::resolve, SessionHead, SessionStore};
use super::{budget, digest, now, schema, terminal, validate, value, Ledger};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LIMIT: usize = 12 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    head: SessionHead,
    root: String,
    ticket: String,
    run: String,
    admission: String,
    instance: String,
    answer: Value,
    updated_at: f64,
}

struct Pending {
    saved: Saved,
    digest: String,
}

fn intact(db: &Connection, saved: &Saved) -> Result<()> {
    let sid = &saved.head.session_id;
    schema::writable(db, sid)?;
    let receipt = &saved.answer["receipt"];
    ensure!(
        saved.answer["role"] == "assistant"
            && saved.answer["run_id"] == saved.run
            && !value(&saved.answer, "text").trim().is_empty()
            && receipt["status"] == "ok"
            && receipt["settled"] == true
            && receipt["run_id"] == saved.run
            && matches!(
                receipt["terminal_reason"].as_str(),
                Some("completed" | "concluded_effect")
            )
            && saved.updated_at.is_finite()
            && saved.updated_at > 0.,
        "invalid prepared reply"
    );
    for (id, width) in [
        (&saved.root, 96),
        (&saved.ticket, 96),
        (&saved.run, 512),
        (&saved.admission, 512),
    ] {
        validate(id, width)?;
    }
    let (total, unresolved): (u64, u64) = db.query_row(
        "SELECT count(*),count(*) FILTER (WHERE state NOT IN ('succeeded','failed'))
         FROM astb_outer_tool_call WHERE chat_id=? AND run_id=?",
        [sid, &saved.run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        unresolved == 0 && receipt["tool_calls"] == total,
        "unresolved reply effects"
    );
    Ok(())
}

fn pending(db: &Connection, sid: &str) -> Result<Option<Pending>> {
    let Some((run,admission,raw,hash)) = db.query_row(
        "SELECT run_id,admission_id,payload,payload_sha256 FROM native_reply_checkpoint WHERE chat_id=?",
        [sid], |r| {
            let data = r.get_ref(2)?.as_blob()?;
            if data.len() > LIMIT {return Err(rusqlite::Error::InvalidQuery)}
            Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,data.to_vec(),r.get::<_,String>(3)?))
        }
    ).optional()? else { return Ok(None) };
    ensure!(
        raw.len() <= LIMIT && hash == format!("{:x}", Sha256::digest(&raw)),
        "damaged reply checkpoint"
    );
    let saved: Saved = serde_json::from_slice(&raw)?;
    ensure!(
        saved.head.session_id == sid && saved.run == run && saved.admission == admission,
        "incorrect reply checkpoint owner"
    );
    intact(db, &saved)?;
    for ticket in [&saved.root, &saved.ticket] {
        ensure!(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM astb_input_ticket
             WHERE chat_id=?1 AND ticket_id=?2 AND run_id=?3 AND state='completed'
             AND transcript_committed_at IS NOT NULL AND error='interrupted_before_settlement'
             AND json_extract(proof_json,'$.chat_id')=?1 AND json_extract(proof_json,'$.ticket_id')=?2
             AND json_extract(proof_json,'$.run_id')=?3 AND json_extract(proof_json,'$.admission_id')=?4
             AND json_extract(proof_json,'$.native_ledger')=?5 AND json_extract(proof_json,'$.root')=?6)",
             params![sid,ticket,run,admission,saved.instance,ticket==&saved.root],|r| r.get::<_,bool>(0))?,
             "missing interrupted admission");
    }
    ensure!(
        terminal::settlement(db, sid, &run, &admission)?.is_none(),
        "reply already settled"
    );
    Ok(Some(Pending {
        saved,
        digest: hash,
    }))
}

pub(super) fn recheck(db: &Connection, sid: &str, expected: &str) -> Result<()> {
    ensure!(
        pending(db, sid)?.is_some_and(|entry| entry.digest == expected),
        "reply checkpoint changed"
    );
    Ok(())
}

fn provisional(receipt: &Value) -> Value {
    let mut prior = receipt.clone();
    prior["status"] = "unknown".into();
    prior["settled"] = false.into();
    prior["settled_at"] = 0.0.into();
    prior
}

impl Saved {
    fn phase(&self, store: &SessionStore) -> Result<Option<(SessionHead, bool)>> {
        let saved = &self.head;
        let sid = &saved.session_id;
        store.read(|snap| {
            let head = resolve(snap.db, sid)?;
            if head.branch_id != saved.branch_id || head.conversation_id != saved.conversation_id {
                return Ok(None);
            }
            let written = head != *saved;
            if written && head.version.checked_sub(1) != Some(saved.version) {
                return Ok(None);
            }
            let user = snap.db.query_row(
                "SELECT t.assistant_node_id,t.run_id,json_extract(u.metadata_json,'$.transcript_id')
                 FROM conversation_turn t JOIN conversation_node u ON u.node_id=t.user_node_id
                 WHERE t.conversation_id=?1 AND t.branch_id=?2 AND u.node_id=?3
                 AND u.turn_id=t.turn_id AND u.role='user' AND u.conversation_id=?1
                 AND json_extract(u.metadata_json,'$.ticket_id')=?4",
                params![saved.conversation_id,saved.branch_id,saved.head_node_id,self.ticket],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))
            ).optional()?;
            let Some((node, run, transcript)) = user else {
                return Ok(None);
            };
            let expected = if self.root == self.ticket {
                format!("turn:{}", self.run)
            } else {
                format!("turn:{}:{}", self.run, self.ticket)
            };
            if transcript != expected {
                return Ok(None);
            }
            if written {
                if node != head.head_node_id || run != self.run {
                    return Ok(None);
                }
                ensure!(
                    snap.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM conversation_node a JOIN conversation_edge e
                     ON e.to_node_id=a.node_id AND e.conversation_id=a.conversation_id
                     WHERE a.node_id=?1 AND a.conversation_id=?2 AND e.from_node_id=?3
                     AND a.role='assistant' AND a.content_json=?4 AND a.content_text=?5
                     AND json_extract(a.metadata_json,'$.run_id')=?6
                     AND json_extract(a.metadata_json,'$.run_chat_id')=?7)",
                        params![
                            node,
                            head.conversation_id,
                            saved.head_node_id,
                            self.answer["text"].to_string(),
                            value(&self.answer, "text"),
                            self.run,
                            sid
                        ],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "reply transcript changed"
                );
                let receipt = state::field(snap.db, &head, "last_run_receipt")?.unwrap_or_default();
                ensure!(
                    receipt == receipts::sanitize(&provisional(&self.answer["receipt"])),
                    "reply receipt changed"
                );
            } else {
                ensure!(node.is_empty() && run.is_empty(), "reply already written");
            }
            Ok(Some((head, written)))
        })
    }
}

impl Pending {
    fn notice(&self, written: bool, challenge: &str) -> Result<Value> {
        let saved = &self.saved;
        let status = if written {
            "awaiting_settlement"
        } else {
            "awaiting_transcript"
        };
        let proof = digest(json!([
            "variant1.reply-recovery.v1",
            challenge,
            self.digest,
            status
        ]))?;
        Ok(json!({
            "schema":"variant1.reply-recovery.v1", "kind":"finish_reply",
            "session_id":saved.head.session_id, "task_id":saved.run, "admission_id":saved.admission,
            "ticket_id":saved.ticket, "updated_at":saved.updated_at, "status":status,
            "checkpoint_id":proof, "goal":"Finish saving the existing reply."
        }))
    }
}

impl Ledger {
    pub fn stage_reply(
        &self,
        head: &SessionHead,
        ticket: &str,
        admission: &str,
        assistant: &Value,
    ) -> Result<()> {
        let sid = &head.session_id;
        let run = value(assistant, "run_id");
        let mut answer = json!({"role":"assistant","text":assistant["text"],"run_id":run,"receipt":assistant["receipt"]});
        for key in ["steps", "provider_summaries"] {
            answer[key] = Value::Array(display::steps(&assistant[key], key));
        }
        self.transaction(true,|db|{
            let root=self.owner(db,sid,run,admission,true)?;
            let saved=Saved{head:head.clone(),root,ticket:ticket.into(),run:run.into(),
                admission:admission.into(),instance:self.instance.clone(),answer,updated_at:now()?};
            intact(db,&saved)?;
            let raw=serde_json::to_vec(&saved)?;
            ensure!(raw.len()<=LIMIT,"reply checkpoint too large");
            let hash=format!("{:x}",Sha256::digest(&raw));
            budget::charge(db,sid,run,&saved.answer["receipt"])?;
            ensure!(db.execute(
                "INSERT INTO native_reply_checkpoint(chat_id,run_id,admission_id,payload,payload_sha256)
                 VALUES(?,?,?,?,?) ON CONFLICT(chat_id) DO UPDATE SET run_id=excluded.run_id,
                 admission_id=excluded.admission_id,payload=excluded.payload,payload_sha256=excluded.payload_sha256",
                 params![sid,run,admission,raw,hash])?==1,"could not stage reply");
            Ok(())
        })
    }

    pub fn reply_notice(
        &self,
        store: &SessionStore,
        sid: &str,
        challenge: &str,
    ) -> Result<Option<Value>> {
        let Some(entry) = self.transaction(false, |db| pending(db, sid))? else {
            return Ok(None);
        };
        let Some((_, written)) = entry.saved.phase(store)? else {
            return Ok(None);
        };
        Ok(Some(entry.notice(written, challenge)?))
    }

    pub fn finish_saved_reply(
        &self,
        store: &SessionStore,
        sid: &str,
        challenge: &str,
        expected: &Value,
    ) -> Result<()> {
        let entry = self
            .transaction(false, |db| pending(db, sid))?
            .context("missing reply checkpoint")?;
        let saved = &entry.saved;
        let (head, written) = saved.phase(store)?.context("stale transcript")?;
        ensure!(
            entry.notice(written, challenge)? == *expected,
            "stale reply review"
        );
        let receipt = &saved.answer["receipt"];
        let head = if written {
            head
        } else {
            store.complete_reply_with_receipt(
                &head,
                &saved.ticket,
                &saved.answer,
                &provisional(receipt),
            )?
        };
        ensure!(
            saved
                .phase(store)?
                .is_some_and(|current| current == (head.clone(), true)),
            "reply transcript changed"
        );
        self.settle_inner(
            sid,
            &saved.run,
            &saved.admission,
            receipt,
            value(&saved.answer, "text"),
            Some(&entry.digest),
        )?;
        store.confirm_reply(&head, receipt)
    }
}
