use super::*;
use rusqlite::Connection;
use std::{fs, path::PathBuf, sync::Arc, time::Duration};
use tempfile::{tempdir, TempDir};
use tokio::time::{sleep, timeout};
use variant1_runtime::{
    artifacts::ArtifactStore,
    coding::{CheckRecipe, CodingConfig},
    execution::ExecutionService,
    execution_store::ExecutionStore,
};

const READY: Duration = Duration::from_secs(15);

#[test]
fn coding_health_reports_missing_git_without_exposing_storage_or_error_details() -> Result<()> {
    let root = tempdir()?;
    let data = root.path().canonicalize()?;
    let artifacts = Arc::new(ArtifactStore::open(data.join("cas"))?);
    let execution = Arc::new(ExecutionService::new(
        Arc::new(ExecutionStore::open(
            data.join("execution.sqlite3"),
            artifacts.clone(),
            4096,
        )?),
        "coding-health",
    )?);
    let mut config = CodingConfig::new(&data);
    config.git_executable = Some(data.join("missing-git"));
    let runtime = CodingRuntime::configured(config, artifacts, execution)?;
    let mut startup = runtime.startup()?;
    startup["errors"] = json!([{"repository_id":"private","error":data}]);
    let health = Health::capture(runtime.clone(), &startup);
    assert_eq!(
        health.status(),
        json!({
            "ready":false, "registered_recipes":0, "status":"degraded",
            "snapshot":"startup", "git_available":false, "repositories":0, "worktrees":0,
            "worktrees_reconciled":0, "checks_reconciled":0, "orphaned_worktrees":0,
            "reconciliation_errors":1
        })
    );
    runtime.register_recipe(CheckRecipe::new(
        "private",
        vec!["sensitive-argument".into()],
    ))?;
    let refreshed = health.status();
    assert_eq!(refreshed["registered_recipes"], 1);
    assert!(!refreshed.to_string().contains("sensitive-argument"));
    Ok(())
}

fn scope() -> Value {
    json!({"chat_id":"chat:fixture","branch_id":"b","workspace_revision":3,"kernel_generation":2})
}

struct Fixture {
    work: WorkService,
    coding: CodingRuntime,
    artifacts: Arc<ArtifactStore>,
    review: String,
    project: PathBuf,
    root: TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
        let root = tempdir()?;
        let dir = root.path().canonicalize()?;
        let project = dir.join("review fixture Ω");
        fs::create_dir_all(project.join(".git/objects"))?;
        fs::create_dir_all(project.join(".git/refs/heads"))?;
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        fs::write(project.join("notes.txt"), "initial\n")?;
        let data = dir.join("data");
        fs::create_dir(&data)?;
        let artifacts = Arc::new(ArtifactStore::open(data.join("cas"))?);
        let execution = Arc::new(ExecutionService::new(
            Arc::new(ExecutionStore::open(
                data.join("execution.sqlite3"),
                artifacts.clone(),
                4096,
            )?),
            "coding-fixture",
        )?);
        let coding = CodingRuntime::open(&data, artifacts.clone(), execution)?;
        coding.startup()?;
        let repo = coding.discover(&project, &scope())?;
        let record = coding.start_review(
            repo["repository_id"].as_str().unwrap(),
            &json!({}),
            &scope(),
        )?;
        let review = record["review_id"].as_str().unwrap().to_owned();
        let work = WorkService::open(&dir, "fixture", 2)?;
        start(&work, &coding)?;
        Ok(Self {
            work,
            coding,
            artifacts,
            review,
            project,
            root,
        })
    }

    fn register(&self, name: &str) -> Result<()> {
        let mut recipe = CheckRecipe::new(
            name,
            vec![
                std::env::current_exe()?.to_string_lossy().into_owned(),
                "--ignored".into(),
                "--exact".into(),
                "native::coding::tests::fixture_recipe".into(),
                "--nocapture".into(),
            ],
        );
        recipe
            .environment
            .insert("CODING_FIXTURE_MODE".into(), name.into());
        recipe.timeout = Duration::from_secs(10);
        self.coding.register_recipe(recipe)
    }

    fn request(&self, id: &str, names: &[&str]) -> Value {
        json!({
            "job_id":id, "kind":CODING_CHECK_JOB,"scope":scope(),
            "owner_kind":"review","owner_id":self.review,
            "input_manifest":{"review_id":self.review,"recipes":names},
            "max_attempts":3,"retry_policy":{"on_lease_expiry":"retry"}
        })
    }

    async fn terminal(&self, id: &str, status: &str) -> Result<Value> {
        self.work.wait_job(&scope(), id, READY).await?;
        let job = self.work.get(id)?;
        assert_eq!(job["status"], status, "{job}");
        Ok(job)
    }

    fn marker(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

#[test]
#[ignore = "subprocess only"]
fn fixture_recipe() {
    let Ok(mode) = std::env::var("CODING_FIXTURE_MODE") else {
        return;
    };
    let dir = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert!(dir.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert_eq!(dir.file_name().unwrap(), "review fixture Ω");
    assert!(matches!(mode.as_str(), "success" | "failure" | "slow"));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.parent().unwrap().join(&mode))
        .unwrap();
    println!("fixture output");
    if mode == "slow" {
        std::thread::sleep(Duration::from_secs(30));
    }
    assert_ne!(mode, "failure");
}

#[tokio::test]
async fn real_registered_recipes_publish_scoped_artifacts_and_report_a_failing_check() -> Result<()>
{
    let f = Fixture::new()?;
    assert!(f.coding.recipes()?.is_empty());
    for name in ["success", "failure"] {
        f.register(name)?;
    }
    f.work
        .enqueue(&f.request("batch", &["success", "failure"]))?;
    f.work.start().await?;
    let job = f.terminal("batch", "succeeded").await?;
    assert_eq!(job["progress"]["passed"], false);
    assert_eq!(job["progress"]["current"], 2);
    assert_eq!(job["attempt"], 1);
    let reference = job["result_ref"].as_str().unwrap();
    assert!(f.artifacts.read_bytes_scoped(reference, "another").is_err());
    let report: Value =
        serde_json::from_slice(&f.artifacts.read_bytes_scoped(reference, "chat:fixture")?)?;
    assert_eq!(report["schema"], "variant1.coding-check-result.v1");
    assert_eq!(report["review_id"], f.review);
    assert_eq!(report["checks"][0]["state"], "passed", "{report}");
    assert_eq!(report["checks"][1]["state"], "failed");
    for (i, name) in ["success", "failure"].iter().enumerate() {
        assert!(f.marker(name).exists());
        let run = &report["checks"][i];
        assert_eq!(run["scope"], scope());
        let log = f
            .artifacts
            .read_bytes_scoped(run["log_ref"].as_str().unwrap(), "chat:fixture")?;
        assert!(String::from_utf8(log)?.contains("fixture output"));
    }
    assert!(f
        .work
        .job_status(&json!({"chat_id":"chat:other"}), "batch")
        .is_err());
    f.work.shutdown().await
}

#[tokio::test]
async fn no_partial_execution_for_invalid_batches_foreign_scopes_or_changed_reviews() -> Result<()>
{
    let f = Fixture::new()?;
    f.register("success")?;
    let mut request = f.request("raw", &["success"]);
    request["input_manifest"]["argv"] = json!(["not-authorized"]);
    f.work.enqueue(&request)?;
    for (name, list) in [
        ("empty", vec![]),
        ("partial", vec!["success", "unregistered"]),
        ("duplicate", vec!["success", "success"]),
    ] {
        f.work.enqueue(&f.request(name, &list))?;
    }
    let mut foreign = f.request("wrong-owner", &["success"]);
    foreign["owner_id"] = "other".into();
    f.work.enqueue(&foreign)?;
    let mut stale = f.request("other-scope", &["success"]);
    stale["scope"]["branch_id"] = "elsewhere".into();
    let job = f.work.enqueue(&stale)?;
    assert!(validate(&f.coding, &job).is_err());
    let mut extra = f.request("extra", &["success"]);
    extra["scope"]["goal_id"] = "other".into();
    let job = f.work.enqueue(&extra)?;
    assert!(validate(&f.coding, &job).is_err());
    f.work.start().await?;
    for id in ["empty", "partial", "duplicate", "raw", "wrong-owner"] {
        f.terminal(id, "failed").await?;
    }
    fs::write(f.project.join("notes.txt"), "changed after the review\n")?;
    f.work.enqueue(&f.request("stale", &["success"]))?;
    f.terminal("stale", "failed").await?;
    assert_eq!(f.work.get("other-scope")?["status"], "failed");
    assert_eq!(f.work.get("extra")?["status"], "failed");
    assert!(f.coding.checks(&f.review, &scope())?.is_empty());
    assert!(!f.marker("success").exists());
    f.work.shutdown().await
}

#[tokio::test]
async fn unconfirmed_recipe_stops_the_batch_without_reporting_success() -> Result<()> {
    let f = Fixture::new()?;
    f.register("success")?;
    f.coding.register_recipe(CheckRecipe::new(
        "missing",
        vec![f.project.join("never-installed").display().to_string()],
    ))?;
    f.work
        .enqueue(&f.request("ambiguous", &["missing", "success"]))?;
    f.work.start().await?;
    let job = f.terminal("ambiguous", "unknown_effect").await?;
    assert_eq!(job["attempt"], 1);
    let rows = f.coding.checks(&f.review, &scope())?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "unknown_effect");
    assert!(!f.marker("success").exists());
    f.work.shutdown().await
}

#[tokio::test]
async fn an_interrupted_attempt_can_never_spawn_a_second_process() -> Result<()> {
    let f = Fixture::new()?;
    f.register("success")?;
    f.work.enqueue(&f.request("retry", &["success"]))?;
    let lease = f.work.claim(&[CODING_CHECK_JOB], READY)?.unwrap();
    f.work.start_job(&lease, false)?;
    let db = Connection::open(f.root.path().join("data/work/work.sqlite3"))?;
    db.execute(
        "UPDATE work_job SET lease_expires_at=0 WHERE job_id='retry'",
        [],
    )?;
    drop(db);
    f.work.reconcile()?;
    assert_eq!(f.work.get("retry")?["status"], "queued");
    f.work.start().await?;
    assert_eq!(f.terminal("retry", "unknown_effect").await?["attempt"], 2);
    assert!(!f.marker("success").exists());
    assert!(f.coding.checks(&f.review, &scope())?.is_empty());
    f.work.shutdown().await
}

#[tokio::test]
async fn cancellation_stops_the_running_check_and_does_not_start_the_next_recipe() -> Result<()> {
    let f = Fixture::new()?;
    f.register("slow")?;
    f.register("success")?;
    f.work.enqueue(&f.request("cancel", &["slow", "success"]))?;
    f.work.start().await?;
    timeout(READY, async {
        while !f.marker("slow").exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    f.work
        .cancel_scoped_job(&scope(), "cancel", "fixture", None)?;
    f.terminal("cancel", "cancelled").await?;
    let rows = f.coding.checks(&f.review, &scope())?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "cancelled");
    assert!(!f.marker("success").exists());
    f.work.shutdown().await
}
