use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

impl ExecutionService {
    pub fn run_bounded_process(
        &self,
        owner: &Value,
        args: &Value,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let started = Instant::now();
        let timeout = actions::duration(args, "timeout", 30.0, 0.1, 86400.0)?;
        let limit =
            actions::count(args, "max_output_bytes", 16 * 1024 * 1024)?.min(512 * 1024 * 1024);
        let plan = Plan::process(owner, args, true)?;
        let key = plan.key.clone();
        let launch = self.launch(plan, &cancelled)?;
        self.collect_bounded(&key, launch, started, timeout, limit, cancelled)
            .map_err(after_launch)
    }

    fn collect_bounded(
        &self,
        key: &Key,
        (mut record, fresh): (Value, bool),
        started: Instant,
        timeout: Duration,
        limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let wait_start = Instant::now();
        let mut timed_out = false;
        let mut was_cancelled = false;
        while live(&record) {
            was_cancelled = cancelled();
            if record["health"]["leader_alive"] == false && !was_cancelled {
                break;
            }
            timed_out = !was_cancelled && wait_start.elapsed() >= timeout;
            if was_cancelled || timed_out {
                if fresh {
                    record = self.stop(key, true)?;
                }
                break;
            }
            thread::sleep(
                timeout
                    .saturating_sub(wait_start.elapsed())
                    .min(Duration::from_millis(40)),
            );
            record = match self.store.get(key.kind, &key.id, None) {
                Ok(record) => record,
                Err(err) => {
                    if fresh {
                        let _ = self.stop(key, true);
                    }
                    return Err(err);
                }
            };
        }
        let end = record["output_cursor"]
            .as_i64()
            .context("missing output cursor")?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut cursor = 0;
        let target = end.min(limit as i64);
        while cursor < target {
            let page = self.store.read_output(
                "process",
                &key.id,
                cursor,
                (target - cursor) as usize,
                1000,
                false,
            )?;
            for frame in page["frames"].as_array().context("missing output frames")? {
                let raw = frame["data_base64"]
                    .as_str()
                    .context("missing output data")?;
                let output = if frame["stream"] == "stderr" {
                    &mut stderr
                } else {
                    &mut stdout
                };
                output.extend(STANDARD.decode(raw)?);
            }
            let next = page["next_cursor"]
                .as_i64()
                .context("missing output cursor")?;
            ensure!(
                next > cursor && next <= target,
                "invalid execution output cursor"
            );
            cursor = next;
        }
        Ok(
            json!({"schema":"variant1.execution-bounded-result.v1","process":record,
            "stdout":String::from_utf8_lossy(&stdout),"stderr":String::from_utf8_lossy(&stderr),
            "artifact_refs":[],"output_cursor":end,"timed_out":timed_out,"cancelled":was_cancelled,
            "truncated":cursor<end,"duration_ms":started.elapsed().as_secs_f64()*1000.0}),
        )
    }
}
