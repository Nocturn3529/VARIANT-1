use super::*;
use std::time::Instant;

pub const CODING_CHECK_JOB: &str = "coding.check.v1";
const CHECK: &str = "SELECT * FROM coding_check_run WHERE check_run_id=?";

#[derive(Clone)]
pub struct CheckRecipe {
    pub name: String,
    pub argv: Vec<String>,
    pub timeout: Duration,
    pub max_log_bytes: usize,
    pub environment: BTreeMap<String, String>,
}

impl CheckRecipe {
    pub fn new(name: &str, argv: Vec<String>) -> Self {
        Self {
            name: name.into(),
            argv,
            timeout: Duration::from_secs(300),
            max_log_bytes: 16 * 1024 * 1024,
            environment: BTreeMap::new(),
        }
    }
}

fn access(owner: &Value, review: &str) -> String {
    nullable(text(owner, "chat_id"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("review:{review}"))
}

impl CodingRuntime {
    pub fn register_recipe(&self, recipe: CheckRecipe) -> Result<()> {
        ensure!(
            !recipe.name.trim().is_empty()
                && !recipe.name.contains('\0')
                && recipe.argv.first().is_some_and(|s| !s.is_empty())
                && recipe.argv.iter().all(|s| !s.contains('\0')),
            "invalid check recipe name or arguments"
        );
        ensure!(
            (Duration::from_millis(100)..=Duration::from_secs(86400)).contains(&recipe.timeout)
                && (1024..=512 * 1024 * 1024).contains(&recipe.max_log_bytes),
            "invalid check log or timeout limit"
        );
        ensure!(
            recipe
                .environment
                .iter()
                .all(|(k, v)| !k.is_empty() && !k.contains(['\0', '=']) && !v.contains('\0')),
            "invalid check environment"
        );
        let mut recipes = lock(&self.0.recipes)?;
        ensure!(
            !recipes.contains_key(&recipe.name),
            "check recipe already exists"
        );
        recipes.insert(recipe.name.clone(), recipe);
        Ok(())
    }
    pub fn recipes(&self) -> Result<Vec<Value>> {
        Ok(lock(&self.0.recipes)?.values().map(|r| json!({"name":r.name,"argv":r.argv,"timeout_s":r.timeout.as_secs_f64(),"max_log_bytes":r.max_log_bytes})).collect())
    }
    pub fn checks(&self, review: &str, requested: &Value) -> Result<Vec<Value>> {
        self.review(review, requested)?;
        self.rows(
            "SELECT * FROM coding_check_run WHERE review_id=? ORDER BY created_at",
            [review],
        )
    }
    pub(super) fn running_checks(&self) -> Result<Vec<Value>> {
        self.rows(
            "SELECT * FROM coding_check_run WHERE state='running' ORDER BY created_at",
            [],
        )
    }

    pub(super) fn finish_check(&self, row: &Value, state: &str, result: &Value) -> Result<Value> {
        let id = required(row, "check_run_id")?;
        self.write(|db| {
            let n = db.execute(
                "UPDATE coding_check_run SET state=?,exit_code=?,log_ref=?,log_sha256=?,duration_ms=?,diagnostic=?,revision=revision+1,completed_at=? WHERE check_run_id=? AND revision=? AND state='running'",
                params![
                    state,
                    result["exit_code"].as_i64(),
                    text(result, "log_ref"),
                    text(result, "log_sha256"),
                    result["duration_ms"].as_f64().unwrap_or_default(),
                    text(result, "diagnostic"),
                    now(),
                    id,
                    row["revision"].as_u64()
                ],
            )?;
            let terminal = one(db, CHECK, [id])?;
            if n == 1 {
                event(db, "check", id, terminal["revision"].as_u64().context("invalid check revision")?, state, &row["scope"], &json!({"exit_code":terminal["exit_code"],"log_ref":terminal["log_ref"]}))?;
            }
            ensure!(terminal["state"] != "running", "check revision changed");
            Ok(terminal)
        })
    }

    pub fn run_check(
        &self,
        review: &str,
        name: &str,
        requested: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let mut owner = owner_scope(requested)?;
        let mut recipe = lock(&self.0.recipes)?
            .get(name)
            .cloned()
            .context("unknown check recipe")?;
        let id = new_execution_id("check")?;
        let (snapshot, run) = {
            let _guard = lock(&self.0.changes)?;
            let record = self.assert_current(review, &owner)?;
            if record["worktree_id"].is_string() {
                owner["worktree_id"] = record["worktree_id"].clone()
            }
            let row = self.write(|db| {
                db.execute(
                    "INSERT INTO coding_check_run(check_run_id,review_id,recipe,argv_json,state,exit_code,head_oid,status_fingerprint,log_ref,log_sha256,duration_ms,scope_json,revision,created_at,started_at,completed_at,diagnostic)
                    VALUES(?1,?2,?3,?4,'running',NULL,?5,?6,'','',0,?7,1,?8,?8,0,'')",
                    params![id, review, name, serde_json::to_string(&recipe.argv)?, text(&record, "head_oid"), required(&record, "status_fingerprint")?, full_scope(&owner).to_string(), now()],
                )?;
                event(db, "check", &id, 1, "running", &owner, &json!({"review_id":review,"recipe":name}))?;
                one(db, CHECK, [&id])
            })?;
            (record, row)
        };
        let started = Instant::now();
        let process_id = format!("proc_{}", sha(format!("coding-check\0{id}").as_bytes()));
        recipe
            .environment
            .entry("GIT_TERMINAL_PROMPT".into())
            .or_insert_with(|| "0".into());
        let command = json!({"argv":recipe.argv,"cwd":snapshot["root"],"process_id":process_id,
            "environment":recipe.environment,"timeout":recipe.timeout.as_secs_f64(),"max_output_bytes":recipe.max_log_bytes});
        let identity = json!({"kind":"review_check","id":id,"scope":owner});
        let cancelled = || {
            cancel()
                || !self
                    .one(CHECK, [&id])
                    .is_ok_and(|v| v["state"] == "running")
        };
        let (completed, mut state, mut diagnostic) = if cancelled() {
            (json!({}), "cancelled", String::from("check cancelled"))
        } else {
            match self
                .0
                .execution
                .run_bounded_process(&identity, &command, cancelled)
            {
                Ok(result) if result["cancelled"] == true || cancelled() => {
                    (result, "cancelled", "check cancelled".into())
                }
                Ok(result) if result["timed_out"] == true => (
                    result,
                    "failed",
                    format!(
                        "check timed out after {} seconds",
                        recipe.timeout.as_secs_f64()
                    ),
                ),
                Ok(result) if result["process"]["exit_code"] == 0 => {
                    (result, "passed", String::new())
                }
                Ok(result) => {
                    let message = format!(
                        "check exited with status {}",
                        result["process"]["exit_code"]
                    );
                    (result, "failed", message)
                }
                Err(_) if cancelled() => (json!({}), "cancelled", "check cancelled".into()),
                Err(e) => (
                    json!({}),
                    "unknown_effect",
                    format!("check execution failed: {e}"),
                ),
            }
        };
        let mut output = b"[stdout]\n".to_vec();
        output.extend(text(&completed, "stdout").as_bytes());
        output.extend(b"\n[stderr]\n");
        output.extend(text(&completed, "stderr").as_bytes());
        if completed["truncated"] == true {
            output.extend(b"\n[log truncated]\n");
            if !diagnostic.is_empty() {
                diagnostic.push_str("; ")
            }
            diagnostic.push_str("log exceeded its bound");
        }
        let exit = if state == "cancelled" || completed["timed_out"] == true {
            None
        } else {
            completed["process"]["exit_code"].as_i64()
        };
        let duration = completed["duration_ms"]
            .as_f64()
            .unwrap_or_else(|| started.elapsed().as_secs_f64() * 1000.);
        let log = self.0.artifacts.put_bytes(
            &output,
            "text/plain; charset=utf-8",
            "coding_check_log",
            &access(&owner, review),
        );
        let evidence = (|| -> Result<Value> {
            let root = Path::new(required(&snapshot, "root")?);
            let after = self.0.git.status(
                root,
                required(&snapshot, "repository_id")?,
                &review::paths(&snapshot["summary"])?,
                false,
                true,
            )?;
            if after["head_oid"] != snapshot["head_oid"]
                || after["fingerprint"] != snapshot["status_fingerprint"]
            {
                if !matches!(state, "cancelled" | "unknown_effect") {
                    state = "failed"
                }
                if !diagnostic.is_empty() {
                    diagnostic.push_str("; ")
                }
                diagnostic.push_str("repository changed while the check was running");
                self.stale(&self.review(review, &owner)?)?;
            }
            Ok(
                json!({"exit_code":exit,"duration_ms":duration,"log_ref":log?,"log_sha256":sha(&output),"diagnostic":diagnostic}),
            )
        })();
        match evidence {
            Ok(result) => self.finish_check(&run, state, &result),
            Err(e) => self.finish_check(
                &run,
                "unknown_effect",
                &json!({"duration_ms":duration,"diagnostic":e.to_string()}),
            ),
        }
    }

    pub fn run_check_job(
        &self,
        manifest: &Value,
        requested: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let owner = owner_scope(requested)?;
        let id = required(manifest, "review_id")?;
        self.review(id, &owner)?;
        let names: Vec<String> = serde_json::from_value(manifest["recipes"].clone())
            .context("invalid check recipe names")?;
        let total = names.len();
        ensure!(total != 0, "no check recipes requested");
        let mut runs = Vec::new();
        let mut interrupted = None;
        for name in names {
            if cancel() {
                interrupted = Some("cancelled");
                break;
            }
            let run = self.run_check(id, &name, &owner, cancel)?;
            interrupted = match run["state"].as_str() {
                Some("unknown_effect") => Some("unknown_effect"),
                Some("cancelled") => Some("cancelled"),
                Some("passed" | "failed") if cancel() => Some("cancelled"),
                Some("passed" | "failed") => None,
                _ => Some("unknown_effect"),
            };
            runs.push(run);
            if interrupted.is_some() {
                break;
            }
        }
        let passed = interrupted.is_none() && runs.iter().all(|r| r["state"] == "passed");
        let mut result = json!({"schema":"variant1.coding-check-result.v1","review_id":id,"checks":runs,"passed":passed});
        let mut reply = json!({"progress":{"phase":"complete","current":runs.len(),"total":total,"message":"Coding checks completed","passed":passed}});
        if let Some(status) = interrupted {
            reply["status"] = status.into();
            result["status"] = status.into();
            reply["progress"]["phase"] = status.into();
            reply["progress"]["message"] = if status == "cancelled" {
                "Coding checks cancelled"
            } else {
                "Coding check outcome unconfirmed"
            }
            .into();
        }
        match self
            .0
            .artifacts
            .put_json(&result, "coding_check_result", &access(&owner, id))
        {
            Ok(reference) => reply["result_ref"] = reference.into(),
            Err(_) if interrupted.is_some() => (),
            Err(error) => return Err(error),
        }
        Ok(reply)
    }
}
