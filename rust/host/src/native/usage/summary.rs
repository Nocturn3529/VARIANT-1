use super::super::{send, Native, Peer};
use super::{cloud, Telemetry};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

fn recent(item: &Value) -> Result<Value> {
    ensure!(
        matches!(
            item["route"]["selected_mode"].as_str(),
            Some("local" | "cloud")
        ) && matches!(item["call_category"].as_str(), Some("agent" | "compaction"))
            && matches!(
                item["outcome"].as_str(),
                Some("succeeded" | "failed" | "cancelled" | "pending")
            ),
        "unrecognized request"
    );
    Ok(json!({
        "route":item["route"]["selected_mode"],"category":item["call_category"],
        "outcome":item["outcome"],"total_tokens":item["usage"]["total_tokens"].as_u64(),
        "images":item["images"]["rendered_count"].as_u64().context("missing image count")?
    }))
}

fn totals(row: &Value) -> Result<Value> {
    let count = |key: &str| row[key].as_u64().context("missing counter");
    let requests = count("requests")?;
    let successful = count("successful_requests")?;
    let failed = count("failed_requests")?;
    let cancelled = count("cancelled_requests")?;
    let local = count("local_requests")?;
    let cloud = count("cloud_requests")?;
    ensure!(
        successful
            .checked_add(failed)
            .and_then(|n| n.checked_add(cancelled))
            == Some(requests)
            && local.checked_add(cloud) == Some(requests),
        "inconsistent counters"
    );
    let cost = match row["cost_status"].as_str() {
        Some("unavailable") => None,
        Some("exact" | "estimated" | "partial") => Some(
            row["cost_usd"]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.)
                .context("invalid amount")?,
        ),
        _ => anyhow::bail!("missing cost status"),
    };
    Ok(
        json!({"requests":requests,"successful_requests":successful,"failed_requests":failed,
        "cancelled_requests":cancelled,"local_requests":local,"cloud_requests":cloud,
        "tokens":count("tokens")?,"cost_status":row["cost_status"],"cost_usd":cost}),
    )
}

impl Telemetry {
    fn summary(&self, sid: &str, days: usize) -> Result<Value> {
        let dir = self.config.lock().ok().context("usage unavailable")?;
        let report = cloud::query(&dir, true, days)?;
        let usage = &report["model_usage"];
        let state = self.state.lock().ok().context("usage ledger unavailable")?;
        let items = state
            .items
            .iter()
            .rev()
            .filter(|r| r["run"]["session_id"] == sid)
            .map(recent)
            .collect::<Result<Vec<_>>>()?;
        Ok(
            json!({"schema":"variant1.usage-summary.v1","start":usage["start"],"end":usage["end"],
            "totals":totals(&usage["totals"])?,"recent":items,
            "ledger_available":state.ledger.is_some(),"ledger_failures":state.failures,
            "aggregate_incomplete":state.unconfirmed_aggregates != 0}),
        )
    }
}

impl Native {
    pub(in crate::native) async fn usage_summary(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let request = msg["request_id"]
            .as_str()
            .filter(|id| (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()));
        let days = msg["days"].as_u64().filter(|n| matches!(n, 1 | 7 | 30));
        let current = !peer.viewed.is_empty() && msg["session_id"] == peer.viewed;
        let mut reply = json!({"type":"model:usage:summary","ok":false,"request_id":request,
            "session_id":current.then_some(&peer.viewed),"days":days});
        if let Some(days) = days.filter(|_| {
            current
                && request.is_some()
                && peer.pinned.is_none()
                && msg.as_object().is_some_and(|fields| fields.len() == 4)
        }) {
            let sid = peer.viewed.clone();
            if self.has_session(&sid).await {
                let telemetry = self.telemetry.clone();
                if let Ok(Ok(report)) =
                    tokio::task::spawn_blocking(move || telemetry.summary(&sid, days as usize))
                        .await
                {
                    reply["result"] = report;
                    reply["ok"] = true.into();
                }
            }
        }
        send(&peer.out, reply).await
    }
}
