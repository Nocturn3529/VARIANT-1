mod nvidia;

use super::{now, Native};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Clone, Default)]
pub(super) struct Sampler {
    serial: Arc<Mutex<()>>,
    samples: Arc<Mutex<Samples>>,
}

#[derive(Default)]
struct Samples {
    system: System,
    latest: Option<(Instant, Value)>,
    history: VecDeque<Value>,
}

fn percent(n: f64, total: f64) -> Option<f64> {
    (total > 0.0 && n.is_finite()).then(|| (n * 100.0 / total).clamp(0.0, 100.0))
}

impl Samples {
    fn observe(&mut self, pids: BTreeMap<u32, &'static str>, gpus: Vec<Value>) -> Result<Value> {
        let previous = self.latest.is_some();
        let system = &mut self.system;
        system.refresh_memory();
        system.refresh_cpu_all();
        let logical = system.cpus().len();
        let requested: Vec<_> = pids.keys().copied().map(Pid::from_u32).collect();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&requested),
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .without_tasks(),
        );
        let mut rss = 0;
        let mut cpu = 0.0;
        let mut processes = Vec::new();
        for pid in &requested {
            let Some(row) = system.process(*pid) else {
                continue;
            };
            rss += row.memory();
            cpu += f64::from(row.cpu_usage());
            processes.push(
                json!({"pid":pid.as_u32(),"name":pids[&pid.as_u32()],"rss_mb":row.memory() >> 20}),
            );
        }
        let total = system.total_memory();
        let available = system.available_memory();
        let used = total.saturating_sub(available);
        let first = system.cpus().first();
        let current = system.global_cpu_usage();
        let utilization =
            (previous && logical > 0 && current.is_finite()).then(|| current.clamp(0.0, 100.0));
        let footprint = (!processes.is_empty()).then_some(rss >> 20);
        let ts = now()?;
        let snapshot = json!({
            "type":"hardware:telemetry","ts":ts,"available":total>0 || logical>0 || !gpus.is_empty(),"gpus":gpus,
            "cpu":{"name":first.map(|c|c.brand()),"logical_processors":logical,
                "physical_cores":System::physical_core_count(),"utilization_pct":utilization,
                "variant1_utilization_pct":previous.then(||percent(cpu,logical as f64*100.0)).flatten(),
                "speed_mhz":first.map(|c|c.frequency()).filter(|clock|*clock>0)},
            "memory":{"total_mb":total>>20,"available_mb":available>>20,"used_mb":used>>20,
                "utilization_pct":percent(used as f64,total as f64),"variant1_used_mb":footprint,
                "variant1_utilization_pct":footprint.and_then(|_|percent(rss as f64,total as f64))},
            "ram_total_mb":total>>20,"ram_available_mb":available>>20,"variant1_rss_mb":footprint,
            "variant1_process_count":processes.len(),"variant1_processes":processes,
            "process_scope":"host_kernels_and_managed_model"
        });
        if snapshot["available"] == true {
            if self.history.len() >= 180 {
                self.history.pop_front();
            }
            self.history.push_back(json!({"ts":ts,"cpu_pct":utilization,
                "ram_used_mb":used>>20,"variant1_rss_mb":footprint,"gpus":gpus}));
        }
        self.latest = Some((Instant::now(), snapshot.clone()));
        Ok(snapshot)
    }
}

impl Sampler {
    fn sample(&self, host: &Native) -> Result<Value> {
        let _guard = self
            .serial
            .lock()
            .map_err(|_| anyhow::anyhow!("hardware samples unavailable"))?;
        let samples = || {
            self.samples
                .lock()
                .map_err(|_| anyhow::anyhow!("hardware samples unavailable"))
        };
        if let Some((at, snapshot)) = &samples()?.latest {
            if at.elapsed() < Duration::from_millis(750) {
                return Ok(snapshot.clone());
            }
        }
        let mut pids = BTreeMap::from([(std::process::id(), "Host")]);
        let mut add = |row: &Value, label: &'static str| {
            if let Some(pid) = row["pid"]
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .filter(|id| *id != 0)
            {
                pids.entry(pid).or_insert(label);
            }
        };
        if let Ok(kernels) = host.kernels.live_inventory() {
            for kernel in &kernels {
                add(kernel, "Python");
            }
        }
        let engine = host.catalog.local.status();
        if engine["ready"] == true && engine["managed"] == true {
            add(&engine, "Local model");
        }
        let gpus = nvidia::sample(&pids, || *host.stopping.borrow());
        samples()?.observe(pids, gpus)
    }

    pub(super) fn project(&self, page: &mut Value) {
        let Ok(samples) = self.samples.try_lock() else {
            return;
        };
        if samples.history.is_empty() {
            return;
        }
        page["hardware_series"] = json!(samples.history);
        page["hardware_available"] = true.into();
        gpu_peaks(&samples.history, &mut page["resource_peaks"]);
        if let Some(peak) = samples
            .history
            .iter()
            .filter_map(|r| r["variant1_rss_mb"].as_u64())
            .max()
        {
            page["resource_peaks"]["variant1_rss_mb"] = peak.into();
        }
    }
}

fn gpu_peaks(history: &VecDeque<Value>, peaks: &mut Value) {
    for row in history
        .iter()
        .flat_map(|sample| sample["gpus"].as_array().into_iter().flatten())
    {
        for (metric, field) in [
            ("utilization_pct", "gpu_utilization_pct"),
            ("variant1_utilization_pct", "variant1_gpu_utilization_pct"),
            ("vram_used_mb", "vram_used_mb"),
            ("temperature_c", "temperature_c"),
            ("power_draw_w", "power_draw_w"),
        ] {
            if let Some(value) = row[metric].as_f64() {
                if peaks[field].as_f64().is_none_or(|peak| value > peak) {
                    peaks[field] = row[metric].clone();
                }
            }
        }
    }
}

impl Native {
    pub(super) async fn hardware_telemetry(self: &Arc<Self>) -> Result<Value> {
        let host = self.clone();
        let permit = self.inference.slots.clone().try_acquire_owned()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            host.inference.hardware.sample(&host)
        })
        .await?
    }
}
