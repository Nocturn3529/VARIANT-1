use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use variant1_runtime::{
    broker::{ToolRegistry, ToolRuntime},
    kernel::{CellRequest, KernelConfig, KernelManager},
    mutation_worker::MutationWorkerClient,
};

const CHAT: &str = "warm";
const INSTALL: &str = r#"
def lookup(path):
    return tools.read_file(path).strip()
report = toolbelt.synthesize(
    lookup, slot=7,
    tests=[{'arguments': {'path': 'demo.txt'}, 'mocks': {'read_file': 'ok'}, 'expected': 'ok'}],
    invoke={'path': 'demo.txt'},
)
assert report['installed'] and report['result'] == 'local'
"#;
const CANCEL: &str = r#"
import asyncio
print("cancel-ready", flush=True)
await asyncio.sleep(20)
with open("late.txt", "w") as f:
    f.write("late")
"#;

fn host_cpu_us() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut stamp = std::mem::MaybeUninit::uninit();
        // The OS initializes the timespec only when clock_gettime succeeds.
        let stamp = unsafe {
            if libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, stamp.as_mut_ptr()) != 0 {
                return None;
            }
            stamp.assume_init()
        };
        Some(stamp.tv_sec as u64 * 1_000_000 + stamp.tv_nsec as u64 / 1_000)
    }
    #[cfg(not(unix))]
    None
}

fn worker_cpu_us(status: &Value) -> Option<u64> {
    let process = &status["resources"]["process"];
    let cpu = process["cpu_user_s"].as_f64()? + process["cpu_system_s"].as_f64()?;
    Some((cpu * 1e6).round() as u64)
}

fn delta(start: Option<u64>, end: Option<u64>) -> Option<u64> {
    end?.checked_sub(start?)
}

struct Fixture<'a> {
    manager: &'a KernelManager,
    tools: &'a ToolRuntime,
    cwd: &'a Path,
    profile: &'a str,
}

impl Fixture<'_> {
    async fn phase(&self, phase: &str, code: &str, count: usize) -> Result<()> {
        let before = self.manager.status(CHAT)?;
        let cpu = host_cpu_us();
        let start = Instant::now();
        let mut walls = Vec::new();
        let mut prepare = Vec::new();
        let mut admitted = Vec::new();
        let mut cancel_us = None;
        let expected = match phase {
            "error" => "error",
            "cancel" => "cancelled",
            _ => "ok",
        };
        if phase == "idle" {
            sleep(Duration::from_secs(1)).await;
        }
        for index in 0..count {
            if phase == "after_idle" {
                sleep(Duration::from_millis(35 + (index as u64 * 7) % 19)).await;
            }
            let id = format!("{phase}-{index}");
            let begin = Instant::now();
            let mut request = CellRequest {
                chat_id: CHAT.into(),
                run_id: "warm-turn".into(),
                outer_tool_call_id: format!("outer-{id}"),
                execution_id: id,
                generation: self.manager.generation(CHAT)?,
                cwd: self.cwd.to_owned(),
                namespace: json!({}),
                code: code.into(),
                timeout: Some(Duration::from_secs(30)),
            };
            let handler = self.tools.prepare(&mut request, "build")?;
            let (stop, cancel) = watch::channel(false);
            let (progress, mut events) = mpsc::channel(64);
            prepare.push(begin.elapsed().as_micros());
            let execution = timeout(
                Duration::from_secs(75),
                self.manager.execute(request, handler, cancel, progress),
            );
            tokio::pin!(execution);
            let mut stopped = None;
            let result = loop {
                tokio::select! {
                    result = &mut execution => break result,
                    Some(event) = events.recv() => {
                        if phase == "cancel" && stopped.is_none() && event["type"] == "stdout"
                            && event["text"].as_str().is_some_and(|s| s.contains("cancel-ready"))
                        {
                            stopped = Some(Instant::now());
                            stop.send_replace(true);
                        }
                    }
                }
            };
            let wall = begin.elapsed().as_micros();
            let Ok(Ok(cell)) = result else {
                anyhow::bail!(
                    "phase {phase} sample {index} failed after {wall} us, timeout={}",
                    result.is_err()
                );
            };
            ensure!(
                cell.status == expected && !cell.retired && cell.generation == 1,
                "phase {phase} sample {index} unexpected outcome after {wall} us"
            );
            if phase != "first" {
                ensure!(before["pid"] == cell.pid, "worker changed");
            }
            if phase == "cancel" {
                cancel_us = Some(
                    stopped
                        .context("cancel marker missing")?
                        .elapsed()
                        .as_micros(),
                );
            }
            walls.push(wall);
            let ms = cell.to_dict()["duration_ms"]
                .as_f64()
                .context("missing cell duration")?;
            admitted.push((ms * 1000.0).round() as u64);
        }
        let elapsed = start.elapsed();
        let host = delta(cpu, host_cpu_us());
        let after = self.manager.status(CHAT)?;
        let worker = delta(worker_cpu_us(&before), worker_cpu_us(&after));
        let syncs = &after["namespace_sync"];
        eprintln!(
            "worker latency {}",
            json!({
                "profile":self.profile, "phase":phase, "count":count,
                "elapsed_us":elapsed.as_micros(), "host_cpu_us":host, "worker_cpu_us":worker,
                "prepare_us":prepare, "wall_us":walls, "admitted_us":admitted,
                "cancel_us":cancel_us, "mounts":syncs["performed"], "skips":syncs["skipped"],
            })
        );
        Ok(())
    }

    async fn run(&self) -> Result<()> {
        self.phase("first", "pass", 1).await?;
        self.phase("idle", "", 0).await?;
        self.phase("after_idle", "pass", 40).await?;
        self.phase("burst", "pass", 40).await?;
        self.phase(
            "read",
            "assert tools.read_file('demo.txt').strip() == 'local'",
            20,
        )
        .await?;
        self.phase("install", INSTALL, 1).await?;
        self.phase("lookup", "assert tools.lookup('demo.txt') == 'local'", 5)
            .await?;
        self.phase("error", "raise ValueError('fixture')", 1)
            .await?;
        self.phase("cancel", CANCEL, 1).await?;
        self.phase(
            "reused",
            "assert tools.read_file('demo.txt').strip() == 'local'",
            1,
        )
        .await?;
        ensure!(!self.cwd.join("late.txt").exists(), "late write");
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires VARIANT1_RUST_TEST_WORKER with a packaged CPython worker"]
async fn packaged_worker_latency() -> Result<()> {
    let worker =
        PathBuf::from(std::env::var_os("VARIANT1_RUST_TEST_WORKER").context("missing worker")?);
    for profile in ["core.v1", "data.v1"] {
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("workspace");
        fs::create_dir(&cwd)?;
        fs::write(cwd.join("demo.txt"), "local\n")?;
        let start = Instant::now();
        let mut config = KernelConfig::packaged(&worker, root.path(), "latency")?;
        config.profile = profile.into();
        config.fanout = 1;
        let manager = KernelManager::open(config)?;
        let opened = start.elapsed();
        let mut registry = ToolRegistry::default();
        registry.mutation_worker(MutationWorkerClient::packaged(
            &worker,
            &root.path().join("mutation-workers"),
        )?);
        let tools = ToolRuntime::with_registry(root.path(), "latency", &manager, registry)?;
        tools.select(CHAT, "build")?;
        tools.set_mutation(CHAT, true, 0, &json!({"kind":"user","id":"fixture"}))?;
        eprintln!(
            "worker latency {}",
            json!({"profile":profile,"phase":"setup",
            "open_us":opened.as_micros(), "tools_us":(start.elapsed()-opened).as_micros()})
        );
        let result = Fixture {
            manager: &manager,
            tools: &tools,
            cwd: &cwd,
            profile,
        }
        .run()
        .await;
        manager.shutdown().await?;
        tools.shutdown()?;
        result?;
    }
    Ok(())
}
