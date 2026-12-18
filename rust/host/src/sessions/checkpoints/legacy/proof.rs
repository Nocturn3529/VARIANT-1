use super::{trimmed, Evidence, SessionHead};
use crate::sessions::{checkpoints::strip_context, history, interactive};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) struct Text {
    pub user: String,
    pub fingerprint: String,
}

fn prior(db: &Connection, head: &SessionHead, messages: &[Value], before: f64) -> Result<()> {
    ensure!(messages.len() <= 4096, "history too large to reconcile");
    let ids = history::ancestry(db, &head.conversation_id, &head.head_node_id)?;
    ensure!(
        ids.len() == messages.len()
            && ids.last().map(String::as_str).unwrap_or_default() == head.head_node_id,
        "incomplete checkpoint history"
    );
    let mut stmt = db.prepare(
        "SELECT n.role,n.content_json,n.content_text FROM json_each(?1) AS requested
        CROSS JOIN conversation_node n ON n.node_id=requested.value
        WHERE n.conversation_id=?2 AND n.created_at<=?3 AND n.content_ref=''
        ORDER BY requested.key",
    )?;
    let mut rows = stmt.query(params![
        serde_json::to_string(&ids)?,
        head.conversation_id,
        before
    ])?;
    for raw in messages {
        let row = rows.next()?.context("missing history")?;
        let role = row.get_ref(0)?.as_str()?;
        let text = row.get_ref(2)?.as_str()?;
        ensure!(
            matches!(role, "user" | "assistant")
                && raw == &json!({"role":role,"content":text})
                && serde_json::from_str::<String>(row.get_ref(1)?.as_str()?)? == text,
            "prior conversation changed"
        );
    }
    Ok(())
}

pub(super) fn check(db: &Connection, head: &SessionHead, saved: &Evidence) -> Result<Text> {
    let graph = &saved.graph;
    let output = &graph["output"];
    let loop_state = &graph["main"]["loop"];
    let run = &saved.run;
    let reply = output["reply"]
        .as_str()
        .filter(|s| !trimmed(s).is_empty())
        .context("reply unavailable")?;
    ensure!(
        saved.finalized
            && !saved.snapshot_id.is_empty()
            && graph["status"] == "awaiting_transcript"
            && graph["thread_id"] == *run
            && graph["main"]["run"]["id"] == *run
            && graph["main"]["run"]["source"] == "chat"
            && graph["task"]["status"] == "completed"
            && graph["task"]["goal"] == graph["goal"]
            && graph["host_context_extents_revision"] == 1
            && graph["work_scope"] == json!({"chat_id":head.session_id})
            && graph["input"]["delivered"] == json!([])
            && graph["errors"] == json!([])
            && loop_state["route"] == "finalize"
            && loop_state["actions"] == json!([])
            && loop_state["reply"] == reply
            && loop_state["interrupted"] == false
            && loop_state["goal_observation"]["goal_id"] == ""
            && output["completion_status"] == "ok"
            && output["snapshot_terminal_status"] == "completed"
            && output["interrupted"] == false
            && output["stop_reason"] == "stop"
            && output["terminal_reason"] == "completed"
            && output["transcript_committed"] == false,
        "unverified terminal answer"
    );
    let [system, history @ .., current, last] = graph["messages"]
        .as_array()
        .context("no messages")?
        .as_slice()
    else {
        anyhow::bail!("incomplete terminal answer")
    };
    ensure!(
        system["role"] == "system"
            && last == &json!({"role":"assistant","content":reply})
            && current["role"] == "user"
            && current["content"].is_string()
            && current
                .as_object()
                .is_some_and(|m| m.keys().all(|k| matches!(
                    k.as_str(),
                    "content"
                        | "role"
                        | "variant1_host_context_prefix_chars"
                        | "variant1_host_context_suffix_chars"
                ))),
        "unsupported replay format"
    );
    prior(
        db,
        head,
        history,
        graph["created_at"].as_f64().context("no creation time")?,
    )?;
    let mut goal = current.clone();
    goal.as_object_mut()
        .unwrap()
        .remove("variant1_host_context_suffix_chars");
    ensure!(
        strip_context(goal)?.is_some_and(|m| m["content"] == graph["goal"]),
        "goal mismatch"
    );
    let raw = strip_context(current.clone())?.context("empty user message")?;
    let user = raw["content"]
        .as_str()
        .filter(|s| !s.is_empty() && *s == trimmed(s))
        .context("no plain text request")?;
    Ok(Text {
        user: user.into(),
        fingerprint: interactive::fingerprint(&json!({"text":user}))?,
    })
}
