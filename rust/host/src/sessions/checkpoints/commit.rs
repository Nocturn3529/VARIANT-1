use super::{
    persist::{self, Serialized},
    portable, private_fields_scrubbed, selected_route, state_limit, SUMMARY,
};
use crate::models::{validate_messages, ToolCall};
use crate::sessions::{
    context::Canonical, interactive::Delivery, now, state, store::resolve, transcript::decode,
    SessionHead, SessionStore,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, Write};
use variant1_runtime::display::text;

struct Budget(usize);

impl Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(buf.len())
            .ok_or_else(|| io::Error::other("history too large"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn digest(raw: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, raw)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_field(raw: &Value) -> bool {
    raw.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

#[derive(PartialEq)]
struct Proof {
    receipt: Value,
    route: Value,
    prior: Value,
    stopped: Value,
    steps: Value,
    request: String,
    answer: String,
}

impl Proof {
    fn read(
        db: &Connection,
        head: &SessionHead,
        selected: &Value,
        inputs: &[Delivery],
    ) -> Result<Self> {
        ensure!(
            resolve(db, &head.session_id)? == *head,
            "checkpoint head changed"
        );
        let receipt =
            state::field(db, head, "last_run_receipt")?.context("missing terminal receipt")?;
        let run = receipt["run_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256)
            .context("missing receipt run")?;
        ensure!(
            receipt["settled"] == true
                && matches!(receipt["status"].as_str(), Some("ok" | "cancelled"))
                && receipt["terminal_reason"] != "unknown_effect"
                && receipt["tool_calls"]
                    .as_u64()
                    .is_some_and(|n| n <= 10_000 && (n > 0 || receipt["status"] == "ok"))
                && receipt
                    .get("tool_result_count")
                    .is_none_or(|n| *n == receipt["tool_calls"])
                && receipt["tool_results_by_status"]["unknown_effect"]
                    .as_u64()
                    .unwrap_or(0)
                    == 0
                && receipt["tool_results_by_status"]["needs_reconciliation"]
                    .as_u64()
                    .unwrap_or(0)
                    == 0,
            "checkpoint requires settled tool results"
        );
        let route = state::field(db, head, "model_route")?.context("missing bound route")?;
        ensure!(
            matches!(selected["mode"].as_str(), Some("local" | "cloud"))
                && !selected["model"].as_str().unwrap_or_default().is_empty()
                && (selected["mode"] == "local" || selected["provider"] != "")
                && hash_field(&selected["wire_identity"])
                && ["mode", "provider", "model"]
                    .iter()
                    .all(|key| route[*key] == selected[*key]),
            "checkpoint model route changed"
        );
        for (key, name) in [("routes", "provider"), ("models", "model")] {
            if let Some(values) = receipt[key].as_array().filter(|items| !items.is_empty()) {
                ensure!(
                    values.len() == 1 && values[0] == text(&selected[name], 120, false),
                    "receipt model route changed"
                );
            }
        }
        let mut expected_node = None;
        for input in inputs {
            ensure!(
                input.run == run
                    && expected_node
                        .as_deref()
                        .is_none_or(|id| id == input.previous_node()),
                "ticket chain changed"
            );
            expected_node = Some(input.verify(db, head)?);
        }
        let (request,answer,metadata): (String,String,String) = db.query_row(
            "SELECT u.content_json,a.content_json,a.metadata_json FROM conversation_turn t
             JOIN conversation_node a ON a.node_id=t.assistant_node_id AND a.turn_id=t.turn_id
             JOIN conversation_node u ON u.node_id=t.user_node_id AND u.turn_id=t.turn_id
             JOIN conversation_edge e ON e.from_node_id=u.node_id AND e.to_node_id=a.node_id
             WHERE t.conversation_id=?1 AND t.branch_id=?2 AND t.assistant_node_id=?3
               AND t.run_id=?4 AND t.status='completed'
               AND a.conversation_id=?1 AND u.conversation_id=?1 AND e.conversation_id=?1
               AND u.role='user' AND a.role='assistant' AND e.kind='continuation'
               AND json_extract(a.metadata_json,'$.run_chat_id')=?5
               AND json_extract(a.metadata_json,'$.run_id')=?4
               AND coalesce(json_extract(u.metadata_json,'$.ticket_id'),'')!=''
               AND ((?6 IS NULL AND coalesce(json_extract(u.metadata_json,'$.transcript_id'),'turn:'||?4)='turn:'||?4)
                    OR u.node_id=?6)",
            params![head.conversation_id,head.branch_id,head.head_node_id,run,head.session_id,expected_node],
            |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).context("missing canonical reply for this run")?;
        let mut metadata: Value = serde_json::from_str(&metadata)?;
        let prior = state::field(db, head, "context_projection")?.unwrap_or_else(|| json!({}));
        let stopped = state::field(db, head, "stopped_context")?.unwrap_or_default();
        Ok(Self {
            receipt,
            route,
            prior,
            stopped,
            steps: metadata["steps"].take(),
            request: decode(&request)?,
            answer: decode(&answer)?,
        })
    }

    fn cancelled(&self) -> bool {
        self.receipt["status"] == "cancelled"
    }

    fn validate_results(
        &self,
        rows: &[Value],
        head: &SessionHead,
        canonical: &[Value],
        inputs: &[Delivery],
    ) -> Result<()> {
        let count = self.receipt["tool_calls"]
            .as_u64()
            .context("missing tool count")? as usize;
        let mut seen = HashSet::new();
        let mut pending = HashSet::new();
        let mut results = 0;
        let stored = self.steps.as_array().map(Vec::as_slice).unwrap_or_default();
        let offset = count.saturating_sub(stored.len());
        let prefix = inputs
            .first()
            .map_or(canonical.len(), |root| root.index.saturating_add(1));
        ensure!(
            prefix <= canonical.len() && rows.starts_with(&canonical[..prefix]),
            "checkpoint history mismatch"
        );
        let mut delivered = inputs.iter().skip(1).peekable();
        let mut expected = canonical[prefix..].iter();
        for (index, item) in rows.iter().enumerate().skip(prefix) {
            if let Some(input) = delivered.peek() {
                if index == input.index || (input.follows_answer() && index + 1 == input.index) {
                    let user = index == input.index;
                    ensure!(
                        pending.is_empty()
                            && item["role"] == if user { "user" } else { "assistant" }
                            && expected.next() == Some(item),
                        "interleaved input changed"
                    );
                    if user {
                        delivered.next();
                    }
                    continue;
                }
            }
            ensure!(
                item["variant1_compaction"] != true
                    && item["content"].is_string()
                    && item.get("attachments").is_none(),
                "invalid turn content"
            );
            if item["role"] == "assistant" {
                let calls = item["tool_calls"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .context("missing tool request")?;
                ensure!(pending.is_empty(), "incomplete tool batch");
                for call in calls {
                    let id = call["id"]
                        .as_str()
                        .filter(|id| !id.is_empty() && id.trim() == *id)
                        .context("missing tool identity")?;
                    ensure!(
                        call["type"] == "function" && seen.insert(id) && pending.insert(id),
                        "duplicate tool identity"
                    );
                    let f = &call["function"];
                    let tool = ToolCall {
                        id: id.into(),
                        tool: f["name"].as_str().unwrap_or_default().into(),
                        args: serde_json::from_str(
                            f["arguments"].as_str().context("missing tool arguments")?,
                        )?,
                        argument_error: None,
                        provider_replay: Default::default(),
                    };
                    ensure!(tool.valid_ipython(), "invalid tool request");
                }
            } else {
                let call = item["tool_call_id"]
                    .as_str()
                    .context("missing tool result identity")?;
                ensure!(
                    item["role"] == "tool" && pending.remove(call),
                    "unpaired result"
                );
                if let Ok(result) =
                    serde_json::from_str::<Value>(item["content"].as_str().unwrap_or_default())
                {
                    ensure!(
                        private_fields_scrubbed(&result)
                            && result["hard_restarted"] != true
                            && !matches!(
                                result["status"].as_str(),
                                Some("unknown_effect" | "needs_reconciliation")
                            )
                            && result.get("chat_id").is_none_or(|v| *v == head.session_id)
                            && result
                                .get("run_id")
                                .is_none_or(|v| *v == self.receipt["run_id"])
                            && result.get("outer_tool_call_id").is_none_or(|v| *v == call),
                        "unverified tool result"
                    );
                    if result["schema"] == "variant1.kernel-execution.v1" && results >= offset {
                        let step = stored.get(results - offset).context("missing execution")?;
                        ensure!(
                            step["call_id"].is_string()
                                && result["execution_id"] == step["call_id"]
                                && result["status"] == step["status"],
                            "execution identity changed"
                        );
                    }
                }
                results += 1;
            }
        }
        ensure!(
            delivered.next().is_none()
                && expected.next().is_none()
                && pending.is_empty()
                && results == count
                && seen.len() == count,
            "incomplete tool results"
        );
        Ok(())
    }
}

impl SessionStore {
    pub fn checkpoint_turn(
        &self,
        head: &SessionHead,
        route: &Value,
        history: &[Value],
    ) -> Result<Value> {
        self.checkpoint_delivered(head, route, history, &[], None)
    }

    pub(in crate::sessions) fn checkpoint_delivered(
        &self,
        head: &SessionHead,
        route: &Value,
        history: &[Value],
        inputs: &[Delivery],
        receipt: Option<&Value>,
    ) -> Result<Value> {
        let route = selected_route(route);
        let proof = self.read(|s| Proof::read(s.db, head, &route, inputs))?;
        ensure!(
            receipt.is_none_or(|expected| *expected == proof.receipt),
            "settlement differs from the transcript receipt"
        );
        serde_json::to_writer(Budget(state_limit()?), history)?;
        let mut view = self.provider_projection(head, &route)?;
        let Value::Array(mut messages) = view["messages"].take() else {
            anyhow::bail!("missing provider history");
        };
        let answer = messages.pop().context("missing canonical answer")?;
        let user = messages.last().context("missing canonical request")?;
        ensure!(
            answer["role"] == "assistant"
                && answer["content"] == proof.answer
                && answer.get("tool_calls").is_none()
                && answer["variant1_compaction"] != true
                && user["role"] == "user"
                && user["content"] == proof.request,
            "checkpoint history mismatch"
        );
        proof.validate_results(history, head, &messages, inputs)?;
        messages = history.to_vec();
        let cancelled = proof.cancelled();
        let coverage = view["cursor"].take();
        if cancelled {
            ensure!(
                proof.stopped["run_id"] == proof.receipt["run_id"]
                    && proof.stopped["coverage"] == coverage,
                "stopped receipt coverage changed"
            );
            messages.retain(|message| message["role"] != "system");
            for message in &mut messages {
                *message = portable(message)?;
            }
            messages.retain(|message| {
                message["role"] == "tool"
                    || message["content"] != ""
                    || message.get("tool_calls").is_some()
            });
        }
        ensure!(validate_messages(&messages), "invalid provider graph");
        let compacted = messages.iter().any(|row| {
            row["role"] == "assistant"
                && row["variant1_compaction"] == true
                && row["variant1_compaction_revision"] == 2
                && row["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(SUMMARY))
        });
        let stamp = now()?;
        let run = proof.receipt["run_id"]
            .as_str()
            .context("missing receipt")?;
        let status = if cancelled { "cancelled" } else { "completed" };
        let mut graph = json!({
            "run_id":run,"thread_id":run,"chat_id":head.session_id,"source":"chat",
            "title":proof.request.chars().take(200).collect::<String>(),"goal":proof.request,"status":status,
            "step":0,"created_at":stamp,"updated_at":stamp,"state_schema_version":1,
            "graph_revision":"chat.ipython.v2","action_surface":"trusted-local.v1",
            "provider_tool_schema_revision":"ipython.portable.v6","host_context_extents_revision":1,
            "projection_model_route":route,"canonical_coverage":coverage,
            "work_scope":{"chat_id":head.session_id,"conversation_id":head.conversation_id,"branch_id":head.branch_id},
            "task":{"task_id":run,"model_name":route["model"],"status":status},
            "output":{"transcript_committed":true,"reply":answer["content"],"snapshot_terminal_status":status,
                "completion_status":proof.receipt["status"],"mood":"neutral"},
            "tools":{},"input":{"delivered":[]},"orchestration":{},"vision":{"degraded":false},
            "browser":{},"desktop":{},"observability":[],"errors":[],"config_name":""
        });
        if inputs.len() > 1 {
            graph["input"]["delivered"] = inputs
                .iter()
                .skip(1)
                .map(|input| json!({"ticket_id":input.ticket,"message_index":input.index}))
                .collect();
        }
        messages.push(answer);
        graph["messages"] = Value::Array(messages);
        let mut records = vec![Serialized::from_state(&graph)?];
        if cancelled {
            graph["evidence_acceptance"] = json!({
                "schema":"variant1.stopped-evidence.acceptance.v1",
                "source_snapshot":records[0].reference(run,1),
                "canonical_coverage":coverage,"settlement_sha256":digest(&graph["messages"])?,
                "prior_projection_sha256":digest(&proof.prior)?,"call_ids":[],
                "host_context_extents_revision":1
            });
            records.push(Serialized::from_state(&graph)?);
        }
        let mut reference = records
            .last()
            .context("missing snapshot")?
            .reference(run, records.len());
        reference["host_context_extents_revision"] = 1.into();
        let mut projection = json!({
            "kind":"native_snapshot","schema":"variant1.context-projection.native.v1",
            "snapshot":reference,"coverage":coverage,"host_context_extents_revision":1,
            "model_route":route,"updated_at":stamp
        });
        if cancelled {
            projection["schema"] = "variant1.context-projection.native.v2".into();
            projection["purpose"] = "stopped_evidence".into();
            projection["evidence"] = graph["evidence_acceptance"].clone();
            projection["model_route"] = selected_route(&Value::Null);
        }
        let publish = cancelled || compacted;
        self.mutate(&head.session_id, |tx, current| {
            ensure!(
                current == head
                    && proof == Proof::read(tx, head, &route, inputs)?
                    && Canonical::read(tx, head, &Value::Null)?.cursor == coverage,
                "checkpoint owner changed"
            );
            persist::save(&self.snapshot_writer()?, &graph, &records)?;
            if publish {
                state::set(tx, head, "context_projection", &projection)?;
            }
            Ok(json!({"snapshot":reference,"projected":publish}))
        })
    }
}
