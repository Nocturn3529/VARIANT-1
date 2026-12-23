use super::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::OnceCell;
use unicode_casefold::UnicodeCaseFold;

const TTL: Duration = Duration::from_secs(90);
const MAX_ENTRIES: usize = 128;
const COOLDOWN: f64 = 180.;
const ATTEMPTS: usize = 2;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[derive(Clone, Serialize)]
struct Health {
    status: &'static str,
    last_latency_ms: u64,
    last_error: String,
    last_checked_at: f64,
    last_success_at: f64,
    consecutive_failures: u32,
    circuit_open_until: f64,
}
impl Default for Health {
    fn default() -> Self {
        Self {
            status: "unknown",
            last_latency_ms: 0,
            last_error: String::new(),
            last_checked_at: 0.,
            last_success_at: 0.,
            consecutive_failures: 0,
            circuit_open_until: 0.,
        }
    }
}
type Key = [u8; 32];
type Shared = OnceCell<Result<Results, String>>;

#[derive(Default)]
struct Inner {
    health: HashMap<&'static str, Health>,
    cache: VecDeque<(Key, Instant, Results)>,
    pending: HashMap<Key, Weak<Shared>>,
    last: Value,
}

#[derive(Default)]
pub(super) struct State(Mutex<Inner>);

impl State {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn status(&self, engines: &[&str]) -> Value {
        let state = self.lock();
        let mut value = json!({
            "engines":engines,"docker_required":false,"api_key_required":false,"mode":"in_process",
            "checked":false,"healthy_engines":0,"engine_count":engines.len(),"degraded":false,
            "last_latency_ms":0,"last_run_at":0.0,"cache_hit":false,"coalesced":false,
            "last_error":"","failed_engines":[],"result_count":0,"cache_ttl_seconds":TTL.as_secs(),
        });
        if let Some(last) = state.last.as_object() {
            for (key, item) in last {
                if value.get(key).is_some() {
                    value[key] = item.clone();
                }
            }
        }
        for name in engines {
            let mut health = state.health.get(*name).cloned().unwrap_or_default();
            if health.circuit_open_until > now() {
                health.status = "circuit_open";
            }
            value["engine_status"][*name] = json!(health);
        }
        value
    }
}

struct Outcome {
    name: &'static str,
    status: &'static str,
    attempts: usize,
    latency: u64,
    error: String,
    rows: Vec<Row>,
}

impl Outcome {
    fn summary(&self) -> Value {
        json!({"name":self.name,"status":self.status,"attempts":self.attempts,"latency_ms":self.latency,"error":self.error})
    }
}

impl WebSearch {
    pub(super) async fn engine(
        &self,
        name: &str,
        query: &str,
        n: usize,
    ) -> Result<Vec<Row>, http::Failure> {
        let ddg = name == "ddg";
        let request = if ddg {
            self.client
                .post(self.settings.ddg.clone())
                .form(&[("q", query)])
        } else {
            self.client.get(self.settings.bing.clone()).query(&[
                ("q", query),
                ("format", "rss"),
                ("setlang", "en"),
                ("cc", "US"),
            ])
        };
        let body = http::body(request.header(
            "Accept",
            "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8",
        ))
        .await?;
        tokio::task::spawn_blocking(move || {
            if ddg {
                parse::ddg(&body, n)
            } else {
                parse::bing(&body, n)
            }
        })
        .await
        .map_err(|_| {
            http::Failure::new(
                "invalid_response",
                "engine response could not be parsed",
                false,
            )
        })?
    }

    async fn run_engine(&self, name: &'static str, query: &str, n: usize) -> Outcome {
        let started = Instant::now();
        let mut outcome = Outcome {
            name,
            status: "circuit_open",
            attempts: 0,
            latency: 0,
            error: String::new(),
            rows: Vec::new(),
        };
        if let Some(health) = self.state.lock().health.get_mut(name) {
            if health.circuit_open_until > now() {
                outcome.error = health.last_error.clone();
                return outcome;
            }
            if health.circuit_open_until > 0. {
                health.circuit_open_until = 0.;
                health.status = "retrying";
            }
        }
        for attempt in 1..=ATTEMPTS {
            outcome.attempts = attempt;
            let result = tokio::time::timeout(Duration::from_secs(6), self.engine(name, query, n))
                .await
                .unwrap_or_else(|_| {
                    Err(http::Failure::new(
                        "timeout",
                        "engine request timed out",
                        true,
                    ))
                });
            match result {
                Ok(rows) => {
                    outcome.status = if rows.is_empty() { "empty" } else { "healthy" };
                    outcome.rows = rows;
                    break;
                }
                Err(failure) if failure.retryable && attempt < ATTEMPTS => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(failure) => {
                    outcome.status = failure.kind;
                    outcome.error = clip(&format!("{}: {}", failure.kind, failure.message), 240);
                    break;
                }
            }
        }
        outcome.latency = started.elapsed().as_millis() as u64;
        let mut state = self.state.lock();
        let health = state.health.entry(name).or_default();
        health.status = if outcome.error.is_empty() {
            outcome.status
        } else {
            "failed"
        };
        health.last_latency_ms = outcome.latency;
        health.last_error = outcome.error.clone();
        health.last_checked_at = now();
        if outcome.error.is_empty() {
            health.consecutive_failures = 0;
            health.circuit_open_until = 0.;
            health.last_success_at = health.last_checked_at;
        } else {
            health.consecutive_failures = health.consecutive_failures.saturating_add(1);
            if health.consecutive_failures >= 2 {
                health.circuit_open_until = health.last_checked_at + COOLDOWN;
            }
        }
        outcome
    }

    async fn uncached(&self, query: &str, limit: usize) -> Result<Results, String> {
        let started = Instant::now();
        let count = (limit + 3).min(10);
        let engines = &self.settings.engines;
        let outcomes = match engines.as_slice() {
            [first, second] => {
                let (a, b) = tokio::join!(
                    self.run_engine(first, query, count),
                    self.run_engine(second, query, count)
                );
                vec![a, b]
            }
            [first] => vec![self.run_engine(first, query, count).await],
            _ => return Err("VARIANT-1 Search needs at least one configured engine".into()),
        };
        let failed = outcomes
            .iter()
            .filter(|o| !o.error.is_empty())
            .map(|o| o.name)
            .collect::<Vec<_>>();
        let errors = outcomes
            .iter()
            .filter(|o| !o.error.is_empty())
            .map(|o| format!("{}: {}", o.name, o.error))
            .collect::<Vec<_>>()
            .join("; ");
        let summaries = outcomes.iter().map(Outcome::summary).collect::<Vec<_>>();
        let batches = outcomes
            .into_iter()
            .map(|o| (o.name, o.rows))
            .collect::<Vec<_>>();
        let rows = parse::fuse(batches, limit);
        let sources = rows
            .iter()
            .map(|row| json!({"url":row.url,"sources":row.engines}))
            .collect::<Vec<_>>();
        let healthy = engines.len() - failed.len();
        let metadata = json!({
            "provider":"variant1","checked":true,"healthy_engines":healthy,"engine_count":engines.len(),
            "degraded":!failed.is_empty(),"last_latency_ms":started.elapsed().as_millis() as u64,
            "last_run_at":now(),"cache_hit":false,"coalesced":false,"last_error":clip(&errors,500),
            "failed_engines":failed,"result_count":rows.len(),"result_sources":sources,"outcomes":summaries,
        });
        self.state.lock().last = metadata.clone();
        if rows.is_empty() && healthy == 0 {
            return Err(format!("VARIANT-1 Search: all engines failed ({errors}). Try again after the engine cooldown, or select another provider."));
        }
        if rows.is_empty() && !failed.is_empty() {
            return Err(format!(
                "VARIANT-1 Search: no results and some engines failed ({errors})."
            ));
        }
        Ok(Results { rows, metadata })
    }

    pub(super) async fn metasearch(&self, query: &str, limit: usize) -> Result<Results> {
        let normalized = query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .case_fold()
            .collect::<String>();
        let key: Key = Sha256::digest(format!("{limit}\0{normalized}")).into();
        let (flight, coalesced) = {
            let mut state = self.state.lock();
            state.cache.retain(|(_, time, _)| time.elapsed() < TTL);
            if let Some(index) = state.cache.iter().position(|(k, _, _)| *k == key) {
                let entry = state
                    .cache
                    .remove(index)
                    .context("web cache entry unavailable")?;
                let mut result = entry.2.clone();
                state.cache.push_back(entry);
                result.metadata["cache_hit"] = true.into();
                result.metadata["coalesced"] = false.into();
                result.metadata["last_latency_ms"] = 0.into();
                result.metadata["last_run_at"] = now().into();
                state.last = result.metadata.clone();
                return Ok(result);
            }
            state.pending.retain(|_, item| item.strong_count() > 0);
            if let Some(flight) = state.pending.get(&key).and_then(Weak::upgrade) {
                (flight, true)
            } else {
                let flight = Arc::new(OnceCell::new());
                state.pending.insert(key, Arc::downgrade(&flight));
                (flight, false)
            }
        };
        let mut result = flight
            .get_or_init(|| async {
                let result = self.uncached(query, limit).await?;
                if !result.rows.is_empty() {
                    let mut state = self.state.lock();
                    if state.cache.len() >= MAX_ENTRIES {
                        state.cache.pop_front();
                    }
                    state.cache.push_back((key, Instant::now(), result.clone()));
                }
                Ok(result)
            })
            .await
            .clone()
            .map_err(anyhow::Error::msg)?;
        result.metadata["coalesced"] = coalesced.into();
        self.state.lock().last = result.metadata.clone();
        Ok(result)
    }
}
