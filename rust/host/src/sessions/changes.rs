use super::{
    display,
    interactive::{Delivery, Ledger},
    project,
    store::resolve,
    SessionHead, SessionStore,
};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;
use variant1_runtime::broker::{
    changes::{TurnCall, TurnScope},
    ToolRuntime,
};

fn visible_run(
    db: &Connection,
    head: &SessionHead,
    run: &str,
    root: Option<&Delivery>,
    calls: &mut [TurnCall],
) -> Result<()> {
    let input = root.map(|delivery| delivery.verify(db, head)).transpose()?;
    let mut statement = db.prepare_cached(
        "WITH RECURSIVE visible(id) AS (
             SELECT ?1 UNION SELECT e.from_node_id FROM visible v CROSS JOIN conversation_edge e
             WHERE e.conversation_id=?2 AND e.to_node_id=v.id AND e.from_node_id IS NOT NULL LIMIT 20000
         )
         SELECT n.role,n.node_id,CASE WHEN n.role='assistant' AND length(CAST(n.metadata_json AS BLOB))<=524288
           AND json_extract(n.metadata_json,'$.run_chat_id')=?6 THEN n.metadata_json -> '$.steps' END
         FROM visible v CROSS JOIN conversation_node n ON n.node_id=v.id
         JOIN conversation_turn t ON t.turn_id=n.turn_id AND t.conversation_id=?2 AND t.branch_id=?3
         WHERE n.conversation_id=?2 AND
           ((n.role='user' AND n.node_id=?4 AND t.user_node_id=n.node_id) OR
            (n.role='assistant' AND t.assistant_node_id=n.node_id AND t.run_id=?5 AND
             json_extract(n.metadata_json,'$.run_id')=?5 AND
             coalesce(json_extract(n.metadata_json,'$.run_chat_id'),?6)=?6))
         ORDER BY n.role='user' DESC,n.created_at DESC LIMIT 9"
    )?;
    let mut rows = statement.query(params![
        head.head_node_id,
        head.conversation_id,
        head.branch_id,
        input,
        run,
        head.session_id
    ])?;
    let mut found = false;
    let mut remaining = 1024 * 1024;
    while let Some(row) = rows.next()? {
        if row.get_ref(0)?.as_str()? == "user" {
            found = true;
            continue;
        }
        if input.is_none() {
            return Ok(());
        }
        let Some(raw) = row.get::<_, Option<String>>(2)? else {
            continue;
        };
        if raw.len() > remaining {
            continue;
        }
        remaining -= raw.len();
        let node = row.get_ref(1)?.as_str()?;
        let annotated = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_session_state s, json_each(s.state_json,'$.message_annotations') a
                WHERE s.runtime_chat_id=? AND s.branch_id=? AND a.key=? AND
                    (json_type(a.value,'$.steps') IS NOT NULL OR json_extract(a.value,'$.clear_steps')=1))",
            params![head.session_id, head.branch_id, node], |r| r.get::<_,bool>(0)
        )?;
        if annotated {
            continue;
        }
        for step in display::steps(&serde_json::from_str(&raw)?, "steps") {
            if step["kind"] == "tool" && step["tool"] == "ipython" {
                if let Some(call) = calls
                    .iter_mut()
                    .find(|c| c.python && !c.execution.is_empty() && step["call_id"] == c.execution)
                {
                    call.preview = step["result_preview"].as_str().map(str::to_owned);
                }
            }
        }
    }
    ensure!(found, "turn is outside this branch");
    Ok(())
}

impl SessionStore {
    pub fn turn_changes(
        &self,
        ledger: &Ledger,
        tools: &ToolRuntime,
        chat: &str,
        run: &str,
    ) -> Result<Value> {
        let (root, calls) = ledger.turn_calls(chat, run)?.unzip();
        let mut calls = calls.unwrap_or_default();
        let (owner, (project, revision)) = self.read(|snapshot| {
            let head = resolve(snapshot.db, chat)?;
            ensure!(
                head.session_id == chat && !self.gateway_owned(snapshot.db, &head)?,
                "turn unavailable"
            );
            visible_run(snapshot.db, &head, run, root.as_ref(), &mut calls)?;
            let state = project::state(snapshot.db, &head)?;
            Ok((head, state))
        })?;
        let project_root = project["root"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute() && !Self::foreign_project_binding(&project));
        let scope = TurnScope {
            chat,
            run,
            branch: &owner.branch_id,
            conversation: &owner.conversation_id,
            revision: revision as u64,
            project: project_root,
        };
        let (items, truncated) = if root.is_some() {
            tools.turn_changes(&scope, &calls)?
        } else {
            (vec![], false)
        };
        self.read(|snapshot| {
            let current = resolve(snapshot.db, chat)?;
            ensure!(
                current == owner
                    && !self.gateway_owned(snapshot.db, &current)?
                    && project::state(snapshot.db, &current)? == (project, revision),
                "turn changed during verification"
            );
            Ok(())
        })?;
        Ok(
            json!({"branch_id":owner.branch_id,"project_revision":revision,"items":items,"truncated":truncated}),
        )
    }
}
