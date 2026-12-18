use super::{
    append, context::Canonical, state, store::resolve, trimmed, SessionHead, SessionStore,
};
use anyhow::{ensure, Result};
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use variant1_runtime::display::text;

const RECEIPT: &str = "last_run_receipt";
const STOPPED: &str = "stopped_context";
const MAX_COUNT: u64 = 1_000_000_000_000;

fn count(raw: &Value, cap: u64) -> u64 {
    raw.as_u64()
        .or_else(|| raw.as_str().and_then(|s| trimmed(s).parse().ok()))
        .or_else(|| raw.as_f64().map(|n| n as u64))
        .unwrap_or_default()
        .min(cap)
}

fn decimal(raw: &Value, digits: usize) -> f64 {
    let value = raw
        .as_f64()
        .or_else(|| raw.as_str().and_then(|s| trimmed(s).parse().ok()))
        .filter(|v| v.is_finite())
        .unwrap_or_default()
        .max(0.0);
    format!("{value:.digits$}").parse().unwrap_or_default()
}

fn strings(value: &Value, width: usize) -> impl Iterator<Item = String> + '_ {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(move |v| text(v, width, false))
        .filter(|s| !s.is_empty())
}

fn distribution(raw: &Value) -> (BTreeMap<String, u64>, bool) {
    let mut values = BTreeMap::<String, u64>::new();
    let mut truncated = false;
    if let Some(entries) = raw.as_object() {
        truncated = entries.len() > 128;
        for (name, value) in entries.iter().take(128) {
            let key = text(
                &json!(name
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()),
                80,
                false,
            );
            if key.is_empty() {
                continue;
            }
            if values.len() >= 32 && !values.contains_key(&key) {
                truncated = true;
                continue;
            }
            let amount = count(value, 10_000);
            if amount > 0 {
                *values.entry(key).or_default() += amount;
            }
        }
    }
    (values, truncated)
}

fn usage(raw: &Value, direct: bool) -> Value {
    if !raw.is_object() {
        return json!({});
    }
    let mut out = json!({
        "llm_calls":count(&raw["llm_calls"],100_000),
        "total_tokens":count(&raw["total_tokens"],MAX_COUNT),
        "cost_usd":decimal(&raw["cost_usd"],8),
    });
    if direct {
        out["inference_time_s"] = decimal(&raw["inference_time_s"], 3).into();
        for key in ["prompt_tokens", "completion_tokens", "cached_input_tokens"] {
            out[key] = count(&raw[key], MAX_COUNT).into();
        }
    } else {
        out["wall_time_s"] = decimal(&raw["wall_time_s"], 3).into();
    }
    out
}

pub(super) fn provisional(receipt: &Value) -> Value {
    let mut prior = receipt.clone();
    prior["status"] = "unknown".into();
    prior["settled"] = false.into();
    prior["settled_at"] = 0.0.into();
    prior
}

pub(super) fn sanitize(raw: &Value) -> Value {
    if !raw.is_object() {
        return json!({});
    }
    let sequence: Vec<_> = strings(&raw["tool_sequence"], 80).take(64).collect();
    let mut calls = BTreeMap::<String, u64>::new();
    for (key, n) in raw["tool_calls_by_name"]
        .as_object()
        .into_iter()
        .flatten()
        .take(256)
    {
        let name = text(&json!(key), 80, false);
        if !name.is_empty() {
            calls.insert(name, count(n, 10_000));
        }
    }
    if calls.is_empty() {
        for name in &sequence {
            *calls.entry(name.clone()).or_default() += 1;
        }
    }
    let mut categories = BTreeMap::new();
    for category in ["agent", "memory", "compaction"] {
        let n = count(&raw["llm_calls_by_category"][category], 1000);
        if n > 0 {
            categories.insert(category, n);
        }
    }
    let mut out = json!({
        "version":2,
        "llm_calls_by_category":categories,
        "tool_sequence":sequence,
        "tool_calls_by_name":calls,
        "direct_usage":usage(&raw["direct_usage"],true),
        "descendant_usage":usage(&raw["descendant_usage"],false),
        "descendants":{},
    });
    for (key, limit, default) in [
        ("run_id", 64, ""),
        ("status", 24, "unknown"),
        ("stop_reason", 40, ""),
        ("terminal_reason", 80, ""),
        ("cause_class", 24, "unknown"),
    ] {
        let value = text(&raw[key], limit, false);
        out[key] = if value.is_empty() {
            default.into()
        } else {
            value.into()
        };
    }
    for key in ["tool_sequence_truncated", "cost_known", "settled"] {
        out[key] = (raw[key] == true).into();
    }
    for (key, cap) in [
        ("tool_calls", 10_000),
        ("llm_calls", 3000),
        ("prompt_tokens", MAX_COUNT),
        ("completion_tokens", MAX_COUNT),
        ("cached_input_tokens", MAX_COUNT),
        ("total_tokens", MAX_COUNT),
        ("length_recoveries", 1000),
        ("provider_attempts", 100_000),
        ("clean_replays", 1000),
    ] {
        out[key] = count(&raw[key], cap).into();
    }
    if out["tool_calls"] == 0 {
        out["tool_calls"] = calls.values().sum::<u64>().into();
    }
    if out["llm_calls"] == 0 {
        out["llm_calls"] = categories.values().sum::<u64>().into();
    }
    for (key, digits) in [
        ("inference_time_s", 3),
        ("wall_time_s", 3),
        ("cost_usd", 8),
        ("settled_at", 6),
    ] {
        out[key] = decimal(&raw[key], digits).into();
    }
    for key in ["routes", "models"] {
        let values: BTreeSet<_> = strings(&raw[key], 120).collect();
        out[key] = json!(values.into_iter().take(12).collect::<Vec<_>>());
    }
    let children = &raw["descendants"];
    if children.is_object() {
        out["descendants"] = json!({
            "total":count(&children["total"],MAX_COUNT),
            "active":count(&children["active"],MAX_COUNT),
            "terminal":count(&children["terminal"],MAX_COUNT),
            "ids":strings(&children["ids"],96).take(32).collect::<Vec<_>>(),
            "truncated":children["truncated"]==true,
        });
    }
    if raw["tool_results_observed"] == true
        || raw.get("tool_results_by_status").is_some()
        || raw.get("tool_error_codes").is_some()
    {
        let (statuses, status_cut) = distribution(&raw["tool_results_by_status"]);
        let (errors, error_cut) = distribution(&raw["tool_error_codes"]);
        let omitted = count(&raw["tool_result_observations_truncated"], 1_000_000);
        let retained: u64 = statuses.values().sum();
        let observed = count(&raw["tool_result_count"], 1_000_000).max(retained + omitted);
        out["tool_results_observed"] = true.into();
        out["tool_result_count"] = observed.into();
        out["tool_results_by_status"] = json!(statuses);
        out["tool_error_codes"] = json!(errors);
        out["tool_results_without_error_code"] =
            count(&raw["tool_results_without_error_code"], 10_000).into();
        out["tool_result_observations_truncated"] = omitted.into();
        out["tool_result_status_distribution_truncated"] =
            (raw["tool_result_status_distribution_truncated"] == true
                || status_cut
                || retained < observed)
                .into();
        out["tool_error_code_distribution_truncated"] =
            (raw["tool_error_code_distribution_truncated"] == true || error_cut || omitted > 0)
                .into();
    }
    out
}

pub(super) fn save(tx: &Transaction<'_>, owner: &SessionHead, receipt: &Value) -> Result<()> {
    if receipt["settled"] == true && receipt["status"] == "cancelled" {
        let current = state::field(tx, owner, STOPPED)?.unwrap_or_default();
        if current["run_id"] != receipt["run_id"] {
            let canonical = Canonical::read(tx, owner, &Value::Null)?;
            state::set(
                tx,
                owner,
                STOPPED,
                &json!({"run_id":receipt["run_id"],"coverage":canonical.cursor}),
            )?;
        }
    }
    state::set(tx, owner, RECEIPT, receipt)
}

impl SessionStore {
    pub fn complete_reply_with_receipt(
        &self,
        head: &SessionHead,
        ticket: &str,
        reply: &Value,
        receipt: &Value,
    ) -> Result<SessionHead> {
        let clean = sanitize(receipt);
        ensure!(
            clean["run_id"].as_str().is_some_and(|v| !v.is_empty())
                && clean["run_id"] == reply["run_id"],
            "reply receipt identity mismatch"
        );
        self.change_head(head, |tx| {
            append::complete(tx, head, ticket, reply, Some(&clean), self.fts)?;
            let current = resolve(tx, &head.session_id)?;
            save(tx, &current, &clean)
        })
    }

    pub fn confirm_reply(&self, head: &SessionHead, receipt: &Value) -> Result<()> {
        let clean = sanitize(receipt);
        ensure!(
            clean["settled"] == true && clean["run_id"].as_str().is_some_and(|id| !id.is_empty()),
            "missing settled run"
        );
        self.change_head(head, |tx| {
            let prior = state::field(tx, head, RECEIPT)?.unwrap_or_default();
            ensure!(
                prior == sanitize(&provisional(receipt)),
                "provisional receipt changed"
            );
            save(tx, head, &clean)
        })?;
        Ok(())
    }

    pub fn get_last_run_receipt(&self, sid: &str) -> Result<Value> {
        self.read(|snapshot| {
            let owner = resolve(snapshot.db, sid)?;
            Ok(sanitize(
                &state::field(snapshot.db, &owner, RECEIPT)?.unwrap_or_default(),
            ))
        })
    }

    pub fn set_last_run_receipt(
        &self,
        sid: &str,
        receipt: &Value,
        expected_run_id: &str,
    ) -> Result<bool> {
        let expected = trimmed(expected_run_id);
        let clean = sanitize(receipt);
        self.mutate(sid, |tx, owner| {
            if !expected.is_empty()
                && state::field(tx, owner, RECEIPT)?.unwrap_or_default()["run_id"] != expected
            {
                return Ok(false);
            }
            if receipt.is_null() {
                return state::remove(tx, owner, RECEIPT);
            }
            ensure!(
                clean["run_id"].as_str().is_some_and(|v| !v.is_empty())
                    && clean["run_id"] == receipt["run_id"],
                "invalid receipt identity"
            );
            save(tx, owner, &clean)?;
            Ok(true)
        })
    }

    pub fn get_stopped_context_coverage(&self, sid: &str, run_id: &str) -> Result<Option<Value>> {
        self.read(|snapshot| {
            let owner = resolve(snapshot.db, sid)?;
            let saved = state::field(snapshot.db, &owner, STOPPED)?.unwrap_or_default();
            Ok((saved["run_id"] == run_id && saved["coverage"].is_object())
                .then(|| saved["coverage"].clone()))
        })
    }
}
