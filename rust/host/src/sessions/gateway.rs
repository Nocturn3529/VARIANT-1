use super::{
    append, now, receipts,
    store::{fixed_id, resolve},
    trimmed, SessionHead, SessionStore, ANCESTRY,
};
use crate::gateway::{RouteKey, Ticket, Turn};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const ADMIT: &str = "gateway.admitted";
const FINISH: &str = "gateway.completed";

pub(super) fn identity(route: &RouteKey) -> Result<(String, String)> {
    route.validate()?;
    let cid = fixed_id("conv", &format!("gateway:v1\0{}", route.key()));
    let bid = fixed_id("branch", &format!("{cid}\0Main"));
    Ok((cid, bid))
}

fn marker(cid: &str) -> String {
    fixed_id("reflog", &format!("gateway:session:v1\0{cid}"))
}

fn binding(route: &RouteKey) -> String {
    let hash = format!("{:x}", Sha256::digest(route.key()));
    json!({"version":1,"route_sha256":hash}).to_string()
}

pub(super) fn bind(db: &Connection, route: &RouteKey, stamp: f64) -> Result<()> {
    let (cid, bid) = identity(route)?;
    db.execute(
        "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,operation,actor,metadata_json,created_at)
         VALUES(?,?,?,'branch.created','gateway',?,?)",
        params![marker(&cid), cid, bid, binding(route), stamp],
    )?;
    Ok(())
}

pub(super) fn marked(db: &Connection, head: &SessionHead) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_reflog WHERE reflog_id=?)",
        [marker(&head.conversation_id)],
        |r| r.get(0),
    )?)
}

pub(super) fn verify(db: &Connection, head: &SessionHead, route: &RouteKey) -> Result<()> {
    let (cid, bid) = identity(route)?;
    ensure!(
        cid == head.conversation_id
            && bid == head.branch_id
            && head.session_id == format!("chat:{bid}"),
        "gateway route does not own this session"
    );
    let bound: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_reflog g
          JOIN conversation_branch b ON b.branch_id=g.branch_id AND b.conversation_id=g.conversation_id
          JOIN conversation c ON c.conversation_id=b.conversation_id AND c.default_branch_id=b.branch_id
          WHERE g.reflog_id=? AND g.conversation_id=? AND g.branch_id=? AND g.actor='gateway'
          AND g.operation='branch.created' AND g.metadata_json=? AND b.parent_branch_id='' AND b.base_node_id='')",
        params![marker(&cid), cid, bid, binding(route)],
        |r| r.get(0),
    )?;
    ensure!(bound, "gateway session ownership unavailable");
    let sealed: bool = db.query_row(
        &format!("{ANCESTRY}, sealed(node_id) AS (
          SELECT new_head_node_id FROM conversation_reflog WHERE branch_id=? AND conversation_id=?
            AND actor='gateway' AND operation IN (?,?))
          SELECT NOT EXISTS(SELECT node_id FROM ancestry WHERE node_id<>'' EXCEPT SELECT node_id FROM sealed)
            AND NOT EXISTS(SELECT node_id FROM sealed EXCEPT SELECT node_id FROM ancestry)"),
        params![head.head_node_id, cid, bid, cid, ADMIT, FINISH],
        |r| r.get(0),
    )?;
    ensure!(sealed, "unverified messages in gateway session");
    Ok(())
}

fn authorize(db: &Connection, head: &SessionHead, ticket: &Ticket) -> Result<()> {
    ticket.validate()?;
    ensure!(
        head.session_id == ticket.session_id,
        "gateway session mismatch"
    );
    verify(db, head, &ticket.route)
}

fn event_id(operation: &str, ticket: &Ticket) -> String {
    fixed_id("reflog", &format!("{operation}\0{}", ticket.ticket_id))
}

fn proof(ticket: &Ticket, run: &str, status: &str, source: Option<&Value>) -> Result<Value> {
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            "gateway.ticket.v1",
            ticket.route.key(),
            &ticket.session_id,
            &ticket.user_id,
            &ticket.message_id,
            &ticket.ticket_id,
            run,
            status,
        ),
    )?;
    let mut proof = json!({"run_id":run,"status":status});
    if let Some(row) = source.filter(|row| row.get("attachments").is_some()) {
        let mut labels = json!({});
        super::attachments::metadata(row, &mut labels, false);
        let files = labels["attachments"]
            .as_array()
            .context("missing gateway attachment labels")?;
        ensure!(
            status == "admitted" && (1..=8).contains(&files.len()),
            "invalid gateway attachment labels"
        );
        serde_json::to_writer(&mut hash, &("gateway.media.v1", files))?;
        proof["attachments"] = labels["attachments"].take();
    }
    proof["identity_sha256"] = format!("{:x}", hash.finalize()).into();
    Ok(proof)
}

fn record(
    db: &Connection,
    previous: &SessionHead,
    ticket: &Ticket,
    run: &str,
    status: &str,
    source: Option<&Value>,
) -> Result<SessionHead> {
    let operation = if status == "admitted" { ADMIT } else { FINISH };
    let next = resolve(db, &ticket.session_id)?;
    db.execute(
        "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,old_head_node_id,
            new_head_node_id,operation,actor,metadata_json,created_at) VALUES(?,?,?,?,?,?,'gateway',?,?)",
        params![
            event_id(operation, ticket), next.conversation_id, next.branch_id,
            previous.head_node_id, next.head_node_id, operation,
            proof(ticket, run, status, source)?.to_string(), now()?
        ],
    )?;
    Ok(next)
}

struct Admission {
    user: String,
    assistant: String,
    run: String,
    turn: String,
}

fn admission(db: &Connection, head: &SessionHead, ticket: &Ticket) -> Result<Option<Admission>> {
    let id = event_id(ADMIT, ticket);
    let event: Option<(String, String, String, String)> = db.query_row(
        "SELECT conversation_id,branch_id,new_head_node_id,metadata_json FROM conversation_reflog
         WHERE reflog_id=? AND operation=? AND actor='gateway'",
        params![id, ADMIT],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    let Some((cid, bid, user, raw)) = event else {
        ensure!(
            !append::recorded(db, &head.branch_id, "ticket_id", &ticket.ticket_id)?,
            "missing gateway ticket proof"
        );
        return Ok(None);
    };
    let data: Value = serde_json::from_str(&raw)?;
    let run = data["run_id"].as_str().context("missing gateway run")?;
    ensure!(
        head.conversation_id == cid
            && head.branch_id == bid
            && !run.is_empty()
            && data == proof(ticket, run, "admitted", Some(&data))?,
        "gateway ticket identity mismatch"
    );
    let mut metadata =
        json!({"ticket_id": ticket.ticket_id, "transcript_id": format!("turn:{run}")});
    super::attachments::metadata(&data, &mut metadata, false);
    let (turn, assistant): (String, String) = db.query_row(
        "SELECT t.turn_id,t.assistant_node_id FROM conversation_turn t
          JOIN conversation_node u ON u.node_id=t.user_node_id AND u.turn_id=t.turn_id AND u.conversation_id=t.conversation_id
          WHERE t.conversation_id=? AND t.branch_id=? AND t.user_node_id=? AND t.status='completed'
            AND u.role='user' AND u.metadata_json=? AND u.content_ref='' AND u.content_text<>''
            AND ((t.assistant_node_id='' AND t.run_id='') OR (t.assistant_node_id<>'' AND t.run_id=?))",
        params![cid, bid, user, metadata.to_string(), run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).context("gateway user proof mismatch")?;
    Ok(Some(Admission {
        user,
        assistant,
        run: run.to_owned(),
        turn,
    }))
}

fn answer(
    db: &Connection,
    head: &SessionHead,
    ticket: &Ticket,
    admitted: &Admission,
) -> Result<Option<String>> {
    let (raw, content, text): (String, String, String) = db.query_row(
        "SELECT g.metadata_json,a.content_json,a.content_text FROM conversation_reflog g
          JOIN conversation_node a ON a.node_id=g.new_head_node_id AND a.conversation_id=g.conversation_id
          JOIN conversation_edge e ON e.from_node_id=g.old_head_node_id AND e.to_node_id=a.node_id
              AND e.conversation_id=g.conversation_id AND e.kind='continuation'
          WHERE g.reflog_id=? AND g.operation=? AND g.actor='gateway' AND g.conversation_id=? AND g.branch_id=?
            AND g.old_head_node_id=? AND g.new_head_node_id=? AND a.turn_id=? AND a.role='assistant'
            AND a.content_ref='' AND json_extract(a.metadata_json,'$.run_id')=?
            AND json_extract(a.metadata_json,'$.run_chat_id')=?",
        params![
            event_id(FINISH, ticket), FINISH, head.conversation_id, head.branch_id,
            admitted.user, admitted.assistant, admitted.turn, admitted.run, head.session_id
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).context("gateway reply proof mismatch")?;
    let data: Value = serde_json::from_str(&raw)?;
    let status = data["status"]
        .as_str()
        .context("missing gateway receipt status")?;
    ensure!(
        data == proof(ticket, &admitted.run, status, None)?
            && serde_json::from_str::<String>(&content)? == text,
        "gateway receipt mismatch"
    );
    Ok((status == "ok" && !trimmed(&text).is_empty()).then_some(text))
}

impl SessionStore {
    pub fn is_gateway(&self, sid: &str) -> Result<bool> {
        self.read(|snapshot| self.gateway_owned(snapshot.db, &resolve(snapshot.db, sid)?))
    }

    pub fn gateway_head(&self, ticket: &Ticket) -> Result<SessionHead> {
        self.read(|snapshot| {
            let head = resolve(snapshot.db, &ticket.session_id)?;
            authorize(snapshot.db, &head, ticket)?;
            admission(snapshot.db, &head, ticket)?;
            Ok(head)
        })
    }

    pub fn begin_gateway(
        &self,
        expected: &SessionHead,
        turn: &Turn,
        run_id: &str,
    ) -> Result<SessionHead> {
        let ticket = &turn.ticket;
        ensure!(
            !turn.text.is_empty() && turn.text.len() <= 1 << 20 && trimmed(&turn.text) == turn.text,
            "invalid gateway text"
        );
        ensure!(
            !run_id.is_empty()
                && run_id.len() <= 64
                && trimmed(run_id) == run_id
                && variant1_runtime::display::text(&json!(run_id), 64, false) == run_id
                && !run_id.chars().any(char::is_control),
            "invalid gateway run"
        );
        self.mutate(&ticket.session_id, |tx, head| {
            ensure!(head == expected, "gateway session head changed");
            authorize(tx, head, ticket)?;
            let mut user = json!({
                "role":"user", "text":turn.text, "ticket_id":ticket.ticket_id,
                "transcript_id":format!("turn:{run_id}")
            });
            let labels = turn.attachments.labels();
            if !labels.is_empty() {
                user["attachments"] = Value::Array(labels);
            }
            append::segment(tx, head, std::slice::from_ref(&user), self.fts)?;
            record(tx, head, ticket, run_id, "admitted", Some(&user))
        })
    }

    pub fn complete_gateway(
        &self,
        expected: &SessionHead,
        ticket: &Ticket,
        reply: &Value,
        receipt: &Value,
    ) -> Result<SessionHead> {
        let clean = receipts::sanitize(receipt);
        let status = clean["status"].as_str().context("missing gateway status")?;
        ensure!(
            clean["settled"] == true
                && matches!(status, "ok" | "error" | "cancelled")
                && receipt["status"] == status
                && receipt["run_id"] == clean["run_id"]
                && reply["run_id"] == clean["run_id"]
                && ["run_id", "status", "settled"].iter().all(|key| {
                    reply["receipt"]
                        .get(key)
                        .is_none_or(|value| value == &clean[key])
                })
                && reply["role"] == "assistant",
            "invalid gateway receipt"
        );
        let failed;
        let assistant = if status == "ok" {
            ensure!(
                reply["text"]
                    .as_str()
                    .is_some_and(|s| !trimmed(s).is_empty()),
                "empty gateway reply"
            );
            reply
        } else {
            failed = json!({"role":"assistant","run_id":clean["run_id"],"text":""});
            &failed
        };
        self.mutate(&ticket.session_id, |tx, head| {
            ensure!(head == expected, "gateway session head changed");
            authorize(tx, head, ticket)?;
            let pending = admission(tx, head, ticket)?.context("unknown gateway ticket")?;
            ensure!(
                pending.assistant.is_empty()
                    && pending.user == head.head_node_id
                    && clean["run_id"] == pending.run,
                "gateway turn mismatch"
            );
            append::complete(
                tx,
                head,
                &ticket.ticket_id,
                assistant,
                Some(&clean),
                self.fts,
            )?;
            let next = record(tx, head, ticket, &pending.run, status, None)?;
            receipts::save(tx, &next, &clean)?;
            Ok(next)
        })
    }

    pub fn gateway_reply(&self, ticket: &Ticket) -> Result<Option<String>> {
        self.read(|snapshot| {
            let db = snapshot.db;
            let head = resolve(db, &ticket.session_id)?;
            authorize(db, &head, ticket)?;
            let Some(admitted) = admission(db, &head, ticket)?.filter(|a| !a.assistant.is_empty())
            else {
                return Ok(None);
            };
            answer(db, &head, ticket, &admitted)
        })
    }
}
