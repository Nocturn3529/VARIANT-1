mod measurement;

use super::{field, inventory, now, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use reqwest::{redirect, Client};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::{sync::mpsc::Sender, task::JoinHandle};
use variant1_host::models::LocalEngine;
use variant1_runtime::artifacts::files::{Directory, Stage};
use variant1_runtime::bridge::Cancellation;

const DEFAULT_PROMPT: &str = "Explain why local inference is useful in three concise sentences.";
const FILE: &str = "benchmarks.json";

struct Plan {
    endpoint: String,
    model: String,
    runtime: String,
    rounds: u64,
    prompt: String,
}

fn value(data: &Value, name: &str, default: &str, limit: usize) -> Result<String> {
    let raw = match data.get(name) {
        Some(v) => v.as_str().context("invalid benchmark field")?.trim(),
        None => "",
    };
    ensure!(
        raw.len() <= limit && !raw.chars().any(char::is_control),
        "invalid benchmark field"
    );
    Ok(if raw.is_empty() { default } else { raw }.to_owned())
}

impl Plan {
    fn read(data: &Value, local: &LocalEngine) -> Result<Self> {
        let url = value(data, "endpoint", "", 2048)?;
        let root = url.trim_end_matches('/');
        let base = root.strip_suffix("/v1").unwrap_or(root);
        ensure!(
            url.is_empty() || (!inventory::endpoint(base).is_empty() && !base.contains('\\')),
            "invalid endpoint"
        );
        let selection = if url.is_empty() {
            let model = local.current();
            ensure!(
                !model.is_empty() && local.target(&model).is_some(),
                "no selected model"
            );
            model
        } else {
            "default".to_owned()
        };
        let model = value(data, "model", &selection, 2048)?;
        if url.is_empty() {
            ensure!(model == selection, "different local model");
        }
        let runtime = value(
            data,
            "runtime_id",
            if url.is_empty() {
                "llamacpp"
            } else {
                "openai_compatible"
            },
            64,
        )?;
        ensure!(
            !url.is_empty() || runtime == "llamacpp",
            "local runtime changed"
        );
        let rounds = match data.get("rounds") {
            None => 3,
            Some(v) => v
                .as_i64()
                .or_else(|| v.as_str()?.parse().ok())
                .context("invalid round count")?
                .clamp(1, 10) as u64,
        };
        let prompt = data
            .get("prompt")
            .map(|v| v.as_str().context("invalid prompt"))
            .transpose()?
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PROMPT)
            .chars()
            .take(2000)
            .collect();
        Ok(Self {
            endpoint: base.to_owned(),
            model,
            runtime,
            rounds,
            prompt,
        })
    }
}

#[derive(Default)]
pub(super) struct Results {
    current: Mutex<Value>,
    publication: Mutex<()>,
}

impl Results {
    fn state(&self) -> Result<Value> {
        Ok(self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("benchmark state unavailable"))?
            .clone())
    }

    pub(super) fn snapshot(&self, profile: &Path) -> Result<Value> {
        let _guard = self
            .publication
            .lock()
            .map_err(|_| anyhow::anyhow!("benchmark history unavailable"))?;
        let mut page = inventory::benchmarks(profile)?;
        page["job"] = self.state()?;
        Ok(page)
    }

    fn commit(&self, profile: &Path, row: Value, cancel: &Cancellation) -> Result<()> {
        let _guard = self
            .publication
            .lock()
            .map_err(|_| anyhow::anyhow!("benchmark history unavailable"))?;
        save(profile, row, cancel)
    }
}

#[derive(Clone)]
struct Report {
    results: Arc<Results>,
    profile: PathBuf,
    out: Sender<Value>,
    cancel: Cancellation,
}

impl Report {
    fn update(&self, changes: Value) -> Result<Value> {
        let mut current = self
            .results
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("benchmark state unavailable"))?;
        current
            .as_object_mut()
            .context("no benchmark")?
            .extend(changes.as_object().context("invalid changes")?.clone());
        Ok(current.clone())
    }

    async fn publish(&self, changes: Value) -> Result<()> {
        self.update(changes)?;
        let path = self.profile.clone();
        let results = self.results.clone();
        let notice =
            tokio::task::spawn_blocking(move || results.snapshot(&path.canonicalize()?)).await??;
        let _ = self.out.try_send(notice);
        Ok(())
    }
}

struct Task {
    id: String,
    request: String,
    digest: [u8; 32],
    cancel: Cancellation,
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct Benchmarks {
    pub(super) results: Arc<Results>,
    task: tokio::sync::Mutex<Option<Task>>,
    stopped: AtomicBool,
}

impl Benchmarks {
    pub(super) async fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(task) = self.task.lock().await.take() {
            task.cancel.cancel();
            if !task.handle.is_finished() {
                let _ = task.handle.await;
            }
        }
    }

    async fn request(&self, host: &Native, peer: &Peer, data: &Value) -> Result<Option<Value>> {
        let request = value(data, "request_id", "", 200)?;
        ensure!(!request.is_empty(), "missing request identity");
        let mut active = self.task.lock().await;
        ensure!(!self.stopped.load(Ordering::Acquire), "host stopping");
        if data["type"] == "inference:benchmark:cancel" {
            let expected = value(data, "id", "", 128)?;
            let task = active
                .as_mut()
                .filter(|item| item.id == expected)
                .context("unknown benchmark")?;
            let cancelled = if task.handle.is_finished() {
                false
            } else {
                task.cancel.cancel();
                (&mut task.handle).await?;
                self.results.state()?["status"] == "cancelled"
            };
            return Ok(Some(
                json!({"type":"inference:benchmark:cancelled","cancelled":cancelled}),
            ));
        }
        let digest: [u8; 32] = Sha256::digest(serde_json::to_vec(data)?).into();
        if let Some(task) = active.as_ref() {
            if task.request == request {
                ensure!(task.digest == digest, "changed benchmark request");
                let mut job = self.results.state()?;
                job["type"] = "inference:benchmark:job".into();
                return Ok(Some(job));
            }
            ensure!(task.handle.is_finished(), "benchmark running");
        }
        let engine = host.catalog.local.clone();
        let plan = Plan::read(data, &engine)?;
        let id = crate::secret()?[..16].to_owned();
        let job = json!({"id":id,"status":"queued","endpoint":plan.endpoint,"model":plan.model,
             "runtime_id":plan.runtime,"rounds":plan.rounds,"completed_rounds":0,"progress":0,
             "error":"","created_at":now()?});
        let ack = peer.out.try_reserve().context("owner unavailable")?;
        *self
            .results
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("benchmark state unavailable"))? = job.clone();
        let cancel = Cancellation::default();
        let report = Report {
            results: self.results.clone(),
            profile: host.inference.profile.clone(),
            out: peer.out.clone(),
            cancel: cancel.clone(),
        };
        let mut response = job;
        response["type"] = "inference:benchmark:job".into();
        response["request_id"] = data["request_id"].clone();
        ack.send(response);
        let handle = tokio::spawn(async move {
            let result = execute(plan, engine, &report).await;
            let final_state = match result {
                Ok(id) => json!({"status":"done","result_id":id,"progress":100}),
                Err(_) if report.cancel.is_cancelled() => json!({"status":"cancelled"}),
                Err(_) => json!({"status":"failed","error":"Benchmark did not complete."}),
            };
            let _ = report.publish(final_state).await;
        });
        *active = Some(Task {
            id,
            request,
            digest,
            cancel,
            handle,
        });
        Ok(None)
    }
}

async fn execute(mut plan: Plan, engine: LocalEngine, report: &Report) -> Result<String> {
    let lease = if plan.endpoint.is_empty() {
        let lease = tokio::select! {
            biased;
            _=report.cancel.cancelled()=>anyhow::bail!("benchmark cancelled"),
            result=engine.acquire(&plan.model)=>result?,
        };
        let root = lease.profile.url().trim_end_matches('/');
        plan.endpoint = root
            .strip_suffix("/v1/chat/completions")
            .or_else(|| root.strip_suffix("/v1"))
            .unwrap_or(root)
            .to_owned();
        ensure!(lease.profile.is_loopback(), "local model unavailable");
        Some(lease)
    } else {
        None
    };
    report
        .publish(json!({"status":"running","endpoint":plan.endpoint}))
        .await?;
    let client = match lease.as_ref().and_then(|lease| lease.borrowed_transport()) {
        Some(verified) => verified.clone(),
        None => Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(180))
            .build()?,
    };
    let mut samples = Vec::with_capacity(plan.rounds as usize);
    for round in 1..=plan.rounds {
        let sample = tokio::select! {
            biased;
            _=report.cancel.cancelled()=>anyhow::bail!("benchmark cancelled"),
            result=measurement::sample(&client,&plan)=>result?,
        };
        samples.push(sample);
        report
            .publish(
                json!({"completed_rounds":round,"progress":(100*round+plan.rounds/2)/plan.rounds}),
            )
            .await?;
    }
    drop(lease);
    let report = report.clone();
    tokio::task::spawn_blocking(move || {
        let job = report.update(json!({}))?;
        let row = measurement::result(&job, samples)?;
        report
            .results
            .commit(&report.profile.canonicalize()?, row, &report.cancel)?;
        Ok(field(&job, "id").to_owned())
    })
    .await?
}

fn save(profile: &Path, row: Value, cancel: &Cancellation) -> Result<()> {
    let dir = Directory::open(&profile.join("data/inference"), true)?;
    let path = dir.path.join(FILE);
    let previous = inventory::read::<Value>(&path, 8 << 20)?;
    let mut next = previous
        .clone()
        .unwrap_or_else(|| json!({"version":1,"items":[]}));
    ensure!(next["version"] == 1, "unknown benchmark history");
    let rows = next["items"]
        .as_array_mut()
        .context("invalid benchmark history")?;
    ensure!(
        rows.iter()
            .all(|item| item.is_object() && item["id"] != row["id"]),
        "invalid benchmark history"
    );
    rows.push(row);
    rows.drain(..rows.len().saturating_sub(250));
    let data = serde_json::to_vec(&next)?;
    ensure!(data.len() <= 8 << 20, "benchmark history too large");
    let mut stage = Stage::new(&dir)?;
    stage.writer().write_all(&data)?;
    ensure!(
        inventory::read::<Value>(&path, 8 << 20)? == previous,
        "benchmark history changed"
    );
    ensure!(!cancel.is_cancelled(), "benchmark cancelled");
    stage.publish(&dir, FILE.as_ref(), previous.is_some())?;
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn snapshot_waits_for_first_publication_and_still_rejects_external_links() -> Result<()> {
    use std::{fs, sync::mpsc, thread};

    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().canonicalize()?;
    let dir = profile.join("data/inference");
    fs::create_dir_all(&dir)?;
    let results = Results::default();
    let publishing = results.publication.lock().unwrap();
    let staged = dir.join("pending");
    fs::write(&staged, br#"{"version":1,"items":[{"id":"sample"}]}"#)?;
    fs::hard_link(&staged, dir.join(FILE))?;
    assert!(inventory::benchmarks(&profile).is_err());
    let page = thread::scope(|scope| -> Result<_> {
        let (started, ready) = mpsc::channel();
        let snapshot = &results;
        let root = &profile;
        let worker = scope.spawn(move || {
            started.send(()).unwrap();
            snapshot.snapshot(root)
        });
        ready.recv()?;
        assert!(!worker.is_finished());
        fs::remove_file(&staged)?;
        *results.current.lock().unwrap() = json!({"status":"done","result_id":"sample"});
        drop(publishing);
        worker.join().unwrap()
    })?;
    assert_eq!(page["job"]["status"], "done");
    assert_eq!(page["job"]["result_id"], page["items"][0]["id"]);
    fs::hard_link(dir.join(FILE), &staged)?;
    assert!(results.snapshot(&profile).is_err());
    Ok(())
}

impl Native {
    pub(super) async fn benchmark(&self, peer: &Peer, data: &Value) -> Result<()> {
        let Some(mut reply) = self
            .inference
            .benchmarks
            .request(self, peer, data)
            .await
            .unwrap_or_else(|_| {
                Some(json!({"type":"error","error":"inference_operation_unavailable"}))
            })
        else {
            return Ok(());
        };
        reply["request_id"] = field(data, "request_id")
            .chars()
            .take(200)
            .collect::<String>()
            .into();
        send(&peer.out, reply).await
    }
}
