mod cloud;
mod ledger;
mod manifest;
mod snapshot;
mod summary;

use super::field;
use anyhow::{ensure, Context, Result};
use ledger::Ledger;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use variant1_host::models::{AdmittedRequest, ChatProfile, PreparedChatRequest, Usage};

const COUNTS: [&str; 11] = [
    "input_tokens",
    "output_tokens",
    "total_tokens",
    "reasoning_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "tool_prompt_tokens",
    "prompt_token_volume",
    "uncached_input_tokens",
    "token_volume",
    "cost_usd",
];

use super::inference::history;
pub(super) fn billable_output(frame: &Value) -> u64 {
    let usage = &frame["usage"];
    let output = usage["output_tokens"].as_u64().unwrap_or_default();
    if frame["route"]["transport"] == "gemini" {
        output
            .saturating_add(usage["reasoning_tokens"].as_u64().unwrap_or_default())
            .min(1_000_000_000_000)
    } else {
        output
    }
}

pub(super) fn local_name(s: &str) -> &str {
    if s.is_empty() {
        ""
    } else {
        manifest::route_name(s, true)
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn regular(path: &Path) -> Result<bool> {
    let meta = match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    ensure!(meta.is_file(), "invalid usage path");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "shared usage file");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "linked usage file");
        ensure!(
            crate::profile_owner::same_file(&std::fs::File::open(path)?, path)?,
            "shared usage file"
        );
    }
    Ok(true)
}

pub(super) struct Request<'a> {
    pub(super) sid: &'a str,
    pub(super) run_id: &'a str,
    pub(super) goal_id: &'a str,
    pub(super) source: &'a str,
    pub(super) correction: bool,
    pub(super) route: &'a Value,
    pub(super) profile: &'a ChatProfile,
    pub(super) history: &'a [Value],
    pub(super) prepared: &'a PreparedChatRequest,
    pub(super) admitted: &'a AdmittedRequest,
}

struct State {
    ledger: Option<Ledger>,
    items: VecDeque<Value>,
    totals: Value,
    failures: u64,
    unconfirmed_aggregates: u64,
}

impl State {
    fn manifests(&self, owner: Option<&str>, filter: &str) -> Result<Value> {
        let mut totals = if owner.is_some() {
            manifest::totals()
        } else {
            self.totals.clone()
        };
        let mut items = Vec::new();
        for item in &self.items {
            if owner.is_some_and(|id| item["run"]["session_id"] != id) {
                continue;
            }
            if owner.is_some() && item["outcome"] == "succeeded" {
                manifest::count(&mut totals, &item["usage"]);
            }
            if filter.is_empty() || item["manifest_id"] == filter {
                items.push(item.clone());
            }
        }
        if !filter.is_empty() && items.is_empty() {
            if let (Some(owner), Some(ledger)) = (owner, &self.ledger) {
                if let Some(stored) = ledger.lookup(filter, owner)? {
                    items.push(stored);
                }
            }
        }
        Ok(json!({
            "type":"model:request_manifests",
            "items":items,
            "usage_scope":if owner.is_some() {"session_window"}else{"router_lifetime"},
            "usage_totals":totals,
            "dropped_events":0,
            "publish_failures":0,
            "usage_ledger_available":self.ledger.is_some(),
            "usage_ledger_failures":if owner.is_some(){0}else{self.failures},
            "filter_manifest_id":(!filter.is_empty()).then_some(filter)
        }))
    }
}

#[derive(Clone)]
pub(super) struct Telemetry {
    pub(super) local: history::History,
    engine: variant1_host::models::LocalEngine,
    state: Arc<Mutex<State>>,
    config: Arc<Mutex<PathBuf>>,
}

pub(super) struct Recording {
    local: Option<history::Receipt>,
    manifest: Value,
    created: Instant,
    ordinal: Option<i64>,
    partial: Usage,
    split: bool,
    receipt: watch::Receiver<Value>,
    first_token_ms: Option<f64>,
    pub(super) output_started: bool,
    pub(super) generated_content: bool,
    state: Arc<Mutex<State>>,
    published: Option<Instant>,
}

impl Recording {
    pub(super) fn has_receipt(&self) -> bool {
        self.ordinal.is_some()
    }

    fn counts(&self, sample: &Usage, metadata: &Value, partial: bool) -> Value {
        let mut counts = manifest::normalize(sample, metadata, self.split, partial);
        if counts.is_object() {
            counts["call_category"] = self.manifest["call_category"].clone();
        }
        counts
    }

    pub(super) fn first_token(&mut self) {
        if let Some(local) = &self.local {
            local.token();
        }
        self.first_token_ms
            .get_or_insert_with(|| self.created.elapsed().as_secs_f64() * 1000.);
    }

    pub(super) fn manifest(&self) -> Value {
        self.manifest.clone()
    }

    pub(super) fn observe(&mut self, sample: &Usage) {
        if let Some(local) = &self.local {
            local.observe(sample, &Value::Null);
        }
        self.partial = *sample;
        let Some(ordinal) = self.ordinal else { return };
        if self
            .published
            .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let counts = self.counts(sample, &self.receipt.borrow(), true);
        if counts.is_null() {
            return;
        }
        self.published = Some(Instant::now());
        let id = field(&self.manifest, "manifest_id").to_owned();
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(mut state) = state.lock() {
                if state
                    .ledger
                    .as_mut()
                    .is_some_and(|ledger| ledger.patch(ordinal, &id, &counts, None).is_err())
                {
                    state.failures += 1;
                }
            }
        });
    }

    pub(super) fn partial_usage(&self) -> Usage {
        self.partial
    }
}

impl Telemetry {
    pub(super) fn open(profile: &Path, engine: variant1_host::models::LocalEngine) -> Self {
        let root = profile
            .canonicalize()
            .unwrap_or_else(|_| profile.to_owned());
        let ledger = Ledger::open(&root).ok();
        Self {
            local: history::History::open(&root),
            engine,
            config: Arc::new(Mutex::new(root.join("config"))),
            state: Arc::new(Mutex::new(State {
                failures: u64::from(ledger.is_none()),
                unconfirmed_aggregates: 0,
                ledger,
                items: VecDeque::with_capacity(32),
                totals: manifest::totals(),
            })),
        }
    }

    pub(super) async fn begin(&self, input: Request<'_>) -> Recording {
        let local_model = (input.prepared.endpoint == variant1_host::models::Endpoint::Local)
            .then(|| self.engine.current());
        let frame = manifest::build(&input, local_model.as_deref());
        let receipt = input.prepared.response_receipt();
        let split = input.prepared.endpoint == variant1_host::models::Endpoint::Anthropic;
        let pending = frame.clone();
        let state = self.state.clone();
        let ordinal = tokio::task::spawn_blocking(move || {
            let mut inner = state.lock().ok()?;
            let ordinal = match inner.ledger.as_mut().map(|ledger| ledger.record(&pending)) {
                Some(Ok(id)) => id,
                Some(Err(_)) => {
                    inner.failures += 1;
                    None
                }
                None => None,
            };
            if ordinal.is_none() && pending["call_category"] == "compaction" {
                return None;
            }
            if inner.items.len() >= 32 {
                inner.items.pop_front();
            }
            inner.items.push_back(pending);
            ordinal
        })
        .await
        .ok()
        .flatten();
        Recording {
            local: local_model.as_deref().map(|name| {
                self.local.begin(
                    name,
                    if input.source == "compaction" {
                        "compaction"
                    } else {
                        "chat"
                    },
                )
            }),
            manifest: frame,
            created: Instant::now(),
            ordinal,
            partial: Usage::default(),
            split,
            receipt,
            first_token_ms: None,
            output_started: false,
            generated_content: false,
            state: self.state.clone(),
            published: None,
        }
    }

    pub(super) async fn finish(
        &self,
        mut record: Recording,
        measured: &Usage,
        disposition: super::driver::Outcome,
    ) -> (Value, bool) {
        let duration = record.created.elapsed().as_secs_f64();
        let outcome = disposition.status();
        let mut observed = record.receipt.borrow().clone();
        let metrics = if let Some(local) = &mut record.local {
            local.observe(measured, &observed["timings"]);
            local
                .finish_with_metrics(match outcome {
                    "succeeded" => "complete",
                    "cancelled" => "cancelled",
                    _ => "error",
                })
                .await
        } else {
            None
        };
        if outcome == "failed" && observed["limits"]["health"] == "operational" {
            observed["limits"]["health"] = "error".into();
        }
        let mut identity = manifest::identity(&observed["identity"]);
        identity["disposition"] = json!(disposition);
        let counts = record.counts(measured, &observed, outcome != "succeeded");
        let mut frame = record.manifest;
        if let Some(bytes) = observed["wire_body_bytes"].as_u64() {
            frame["request"]["wire_body_bytes"] = bytes.into();
        }
        if let Some(ms) = record.first_token_ms {
            frame["ttft_ms"] = ms.into();
        }
        if let (Some(route), Some(identity)) =
            (frame["route"].as_object_mut(), identity.as_object())
        {
            route.extend(identity.clone());
        }
        frame["usage"] = counts.clone();
        frame["provenance"]["usage_available"] = counts.is_object().into();
        frame["outcome"] = outcome.into();
        frame["duration_s"] = duration.into();
        let completed = frame.clone();
        let config = self.config.clone();
        let confirmed = tokio::task::spawn_blocking(move || {
            let id = field(&completed, "manifest_id");
            let mut confirmed = false;
            if let Ok(mut state) = record.state.lock() {
                state.unconfirmed_aggregates = state.unconfirmed_aggregates.saturating_add(1);
                if let (Some(ledger), Some(ordinal)) = (&mut state.ledger, record.ordinal) {
                    match ledger.patch(ordinal, id, &counts, Some((outcome, duration, &identity))) {
                        Ok(updated) => confirmed = updated,
                        Err(_) => state.failures += 1,
                    }
                }
                if let Some(old) = state
                    .items
                    .iter_mut()
                    .find(|item| item["manifest_id"] == id)
                {
                    old.clone_from(&completed);
                }
                if outcome == "succeeded" {
                    manifest::count(&mut state.totals, &counts);
                }
            }
            let written = config.lock().is_ok_and(|dir| {
                cloud::record(&dir, &completed, &observed, metrics.as_ref()).is_ok()
            });
            if !written {
                eprintln!("[op] level=warn source=usage event=aggregate_unavailable");
            } else if let Ok(mut state) = record.state.lock() {
                state.unconfirmed_aggregates = state.unconfirmed_aggregates.saturating_sub(1);
            }
            confirmed
        })
        .await
        .unwrap_or(false);
        (frame, confirmed)
    }

    pub(super) async fn forget(&self, owner: &str) {
        let state = self.state.clone();
        let id = owner.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut inner) = state.lock() {
                inner.items.retain(|item| item["run"]["session_id"] != id);
            }
        })
        .await;
    }

    pub(super) async fn operations(&self) -> Option<(Value, Value)> {
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || cloud::operations(&config.lock().ok()?))
            .await
            .ok()
            .flatten()
    }

    pub(super) async fn query(&self, msg: &Value, pinned: Option<&str>) -> Result<Value> {
        let mut owner = pinned;
        for name in ["session_id", "chat_id"] {
            if let Some(raw) = msg.get(name) {
                let Some(id) = raw
                    .as_str()
                    .filter(|id| !id.is_empty() && id.trim() == *id && id.len() <= 512)
                else {
                    return Ok(json!({"type":"error","error":"invalid_session_id"}));
                };
                if owner.is_some_and(|prior| prior != id) {
                    return Ok(json!({"type":"error","error":"detached_chat_owner_mismatch"}));
                }
                owner = Some(id);
            }
        }
        let kind = field(msg, "type");
        if kind == "model:request_manifests" {
            let filter = match msg.get("manifest_id") {
                None => String::new(),
                Some(Value::String(value))
                    if value.len() <= 160
                        && (value.trim().is_empty() || manifest::identifier(value.trim())) =>
                {
                    value.trim().to_owned()
                }
                _ => return Ok(json!({"type":"error","error":"invalid_manifest_id"})),
            };
            let owner = owner.map(str::to_owned);
            let state = self.state.clone();
            return tokio::task::spawn_blocking(move || {
                let inner = state.lock().ok().context("manifest state unavailable")?;
                inner.manifests(owner.as_deref(), &filter)
            })
            .await?;
        }
        if pinned.is_some() {
            return Ok(json!({"type":"error","error":"main_deck_required"}));
        }
        let daily = kind == "model:usage";
        ensure!(daily || kind == "cloud:usage", "not a usage request");
        let days = snapshot::days(&msg["days"]);
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || {
            let dir = config.lock().ok().context("usage state unavailable")?;
            cloud::query(&dir, daily, days)
        })
        .await?
    }
}
