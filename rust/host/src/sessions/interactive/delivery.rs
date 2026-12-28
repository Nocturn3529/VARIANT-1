use super::{now, terminal, value, Ledger};
use crate::sessions::{history, receipts, store::resolve, trimmed, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(serde::Serialize, serde::Deserialize)]
pub(in crate::sessions) struct Delivery {
    pub ticket: String,
    pub run: String,
    pub index: usize,
    pub root: bool,
    previous: SessionHead,
    content: String,
    assistant: Option<String>,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

impl Delivery {
    fn transcript(&self) -> String {
        if self.root {
            format!("turn:{}", self.run)
        } else {
            format!("turn:{}:{}", self.run, self.ticket)
        }
    }

    pub(in crate::sessions) fn follows_answer(&self) -> bool {
        self.assistant.is_some()
    }

    pub(in crate::sessions) fn verify(
        &self,
        db: &Connection,
        head: &SessionHead,
    ) -> Result<String> {
        let prior = &self.previous;
        ensure!(
            head.session_id == prior.session_id
                && head.conversation_id == prior.conversation_id
                && head.branch_id == prior.branch_id
                && head.version > prior.version,
            "ticket owner changed"
        );
        let (node, parent, content, encoded): (String, String, String, String) = db.query_row(
            "SELECT n.node_id,coalesce(e.from_node_id,''),n.content_text,n.content_json
             FROM conversation_node n JOIN conversation_turn t ON t.turn_id=n.turn_id AND t.user_node_id=n.node_id
             JOIN conversation_edge e ON e.to_node_id=n.node_id AND e.conversation_id=n.conversation_id
             WHERE t.conversation_id=?1 AND t.branch_id=?2 AND n.conversation_id=?1
             AND n.role='user' AND e.kind='continuation'
             AND json_extract(n.metadata_json,'$.ticket_id')=?3
             AND json_extract(n.metadata_json,'$.transcript_id')=?4",
            params![head.conversation_id, head.branch_id, self.ticket, self.transcript()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        ensure!(
            hash(&content) == self.content && serde_json::from_str::<String>(&encoded)? == content,
            "delivered text changed"
        );
        if let Some(expected) = &self.assistant {
            let (answer, raw): (String, String) = db.query_row(
                "SELECT n.content_text,n.content_json FROM conversation_node n JOIN conversation_turn t
                 ON t.turn_id=n.turn_id AND t.assistant_node_id=n.node_id
                 JOIN conversation_edge e ON e.to_node_id=n.node_id AND e.conversation_id=n.conversation_id
                 WHERE t.conversation_id=?1 AND t.branch_id=?2 AND n.conversation_id=?1 AND n.node_id=?3
                 AND n.role='assistant' AND e.kind='continuation' AND e.from_node_id=?4
                 AND t.run_id=?5 AND json_extract(n.metadata_json,'$.run_id')=?5
                 AND json_extract(n.metadata_json,'$.run_chat_id')=?6",
                params![head.conversation_id, head.branch_id, parent, prior.head_node_id, self.run, head.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            ensure!(
                !self.root
                    && hash(&answer) == *expected
                    && serde_json::from_str::<String>(&raw)? == answer,
                "delivered answer changed"
            );
        } else {
            ensure!(parent == prior.head_node_id, "ticket predecessor changed");
        }
        Ok(node)
    }

    pub(in crate::sessions) fn previous_node(&self) -> &str {
        &self.previous.head_node_id
    }
}

impl Ledger {
    pub fn append_input(
        &self,
        store: &SessionStore,
        head: &SessionHead,
        rows: &[Value],
        run: &str,
        admission: &str,
        index: usize,
    ) -> Result<SessionHead> {
        let sid = &head.session_id;
        let user = rows.last().context("missing input")?;
        let ticket = value(user, "ticket_id");
        ensure!(
            user["role"] == "user"
                && rows.len() <= 2
                && (rows.len() == 1
                    || (rows[0]["role"] == "assistant" && rows[0]["run_id"] == run)),
            "invalid delivered input"
        );
        self.transaction(true, |db| {
            let root = self.owner(db, sid, run, admission, false)? == ticket;
            let plan = Delivery {
                ticket: ticket.into(),
                run: run.into(),
                root,
                index,
                previous: head.clone(),
                content: hash(trimmed(value(user, "text"))),
                assistant: (rows.len() == 2).then(|| hash(value(&rows[0], "text"))),
            };
            ensure!(user["transcript_id"] == plan.transcript(), "wrong input identity");
            let changed = db.execute(
                "UPDATE astb_input_ticket SET proof_json=json_set(proof_json,'$.input',json(?1))
                 WHERE chat_id=?2 AND ticket_id=?3 AND run_id=?4 AND state IN ('running','preparing')
                 AND transcript_committed_at IS NULL AND json_type(proof_json,'$.input') IS NULL
                 AND json_extract(proof_json,'$.native_ledger')=?5 AND json_extract(proof_json,'$.admission_id')=?6
                 AND json_extract(proof_json,'$.root')=?7 AND (?7 OR text=?8)",
                params![serde_json::to_string(&plan)?, sid, ticket, run, self.instance, admission, root, value(user, "text")],
            )?;
            ensure!(changed == 1, "input already submitted");
            Ok(())
        })?;
        let current = store.append(head, rows)?;
        self.committed(sid, ticket, run, admission)
            .context("ticket_receipt_unconfirmed")?;
        Ok(current)
    }

    pub fn checkpoint_turn(
        &self,
        store: &SessionStore,
        head: &SessionHead,
        route: &Value,
        history: &[Value],
        run: &str,
        admission: &str,
    ) -> Result<Value> {
        let sid = &head.session_id;
        let (inputs, receipt) = self.transaction(false, |db| {
            let settled =
                terminal::settlement(db, sid, run, admission)?.context("missing settlement")?;
            let mut stmt = db.prepare(
                "SELECT ticket_id,proof_json,state,error,transcript_committed_at IS NOT NULL,
                        delivery,initial_admission_id,text
                 FROM astb_input_ticket WHERE chat_id=?1 AND run_id=?2",
            )?;
            let mut rows = stmt.query([sid, run])?;
            let mut inputs = Vec::new();
            while let Some(row) = rows.next()? {
                let mut proof: Value = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
                let plan: Delivery = serde_json::from_value(proof["input"].take())?;
                let origin = row.get_ref(6)?.as_str()?;
                let matches_delivery = match row.get_ref(5)?.as_str()? {
                    "initial" => plan.root && origin == admission,
                    "steer" | "follow_up" => {
                        origin.is_empty()
                            && (plan.root || hash(row.get_ref(7)?.as_str()?) == plan.content)
                    }
                    _ => false,
                };
                ensure!(
                    matches_delivery
                        && row.get_ref(0)?.as_str()? == plan.ticket
                        && plan.run == run
                        && row.get_ref(2)?.as_str()? == "completed"
                        && row.get_ref(3)?.as_str()?.is_empty()
                        && row.get::<_, bool>(4)?
                        && proof["delivered_at"].is_number()
                        && proof["native_ledger"] == self.instance
                        && proof["chat_id"] == *sid
                        && proof["ticket_id"] == plan.ticket
                        && proof["root"] == plan.root
                        && proof["run_id"] == run
                        && proof["admission_id"] == admission,
                    "invalid input receipt"
                );
                inputs.push(plan);
            }
            inputs.sort_by_key(|row| row.index);
            ensure!(
                inputs.first().is_some_and(|row| row.root)
                    && inputs
                        .windows(2)
                        .all(|pair| !pair[1].root && pair[0].index < pair[1].index),
                "invalid input order"
            );
            Ok((inputs, receipts::sanitize(&settled["receipt"])))
        })?;
        store.checkpoint_delivered(head, route, history, &inputs, Some(&receipt))
    }

    pub fn reconcile_inputs(&self, store: &SessionStore) -> Result<()> {
        let pending = self.transaction(false, |db| {
            let mut stmt = db.prepare(
                "SELECT t.chat_id,t.ticket_id,t.run_id,t.proof_json FROM astb_input_ticket t
                 JOIN astb_chat_runtime r ON r.chat_id=t.chat_id
                 WHERE r.lifecycle_state='active' AND COALESCE(r.tombstoned_at,0)=0
                 AND t.state='transcript_failed' AND t.error='interrupted_before_settlement'
                 AND t.transcript_committed_at IS NULL AND json_type(t.proof_json,'$.input')='object'
                 AND EXISTS(SELECT 1 FROM astb_input_ticket root
                     WHERE root.chat_id=t.chat_id AND root.run_id=t.run_id
                     AND json_extract(root.proof_json,'$.root')=1
                     AND ((root.delivery='initial' AND root.initial_admission_id=json_extract(root.proof_json,'$.admission_id'))
                        OR (root.delivery='follow_up' AND root.initial_admission_id=''))
                     AND json_extract(root.proof_json,'$.admission_id')=json_extract(t.proof_json,'$.admission_id')
                     AND json_extract(root.proof_json,'$.native_ledger')=json_extract(t.proof_json,'$.native_ledger')
                     AND json_extract(root.proof_json,'$.native_ledger')<>?1)",
            )?;
            let rows = stmt.query_map([&self.instance], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for (sid, ticket, run, raw) in pending {
            let Ok(mut proof) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Ok(plan) = serde_json::from_value::<Delivery>(proof["input"].take()) else {
                continue;
            };
            if plan.ticket != ticket
                || plan.run != run
                || proof["ticket_id"] != ticket
                || proof["chat_id"] != sid
                || proof["run_id"] != run
                || proof["root"] != plan.root
                || value(&proof, "admission_id").is_empty()
                || !store
                    .read(|s| {
                        let head = resolve(s.db, &sid)?;
                        let node = plan.verify(s.db, &head)?;
                        Ok(node == head.head_node_id
                            || history::ancestry(s.db, &head.conversation_id, &head.head_node_id)?
                                .contains(&node))
                    })
                    .unwrap_or(false)
            {
                continue;
            }
            self.transaction(true, |db| {
                db.execute(
                    "UPDATE astb_input_ticket SET state='completed',transcript_committed_at=?1,updated_at=?1,
                     error='input_saved_run_unconfirmed' WHERE chat_id=?2 AND ticket_id=?3 AND run_id=?4
                     AND proof_json=?5 AND state='transcript_failed' AND transcript_committed_at IS NULL",
                    params![now()?, sid, ticket, run, raw],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }
}
