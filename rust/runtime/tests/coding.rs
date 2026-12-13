use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
use variant1_runtime::{
    artifacts::ArtifactStore,
    coding::{CheckRecipe, CodingRuntime},
    execution::ExecutionService,
    execution_store::ExecutionStore,
};

fn owner() -> Value {
    json!({"chat_id":"chat","workspace_id":"project","branch_id":"thread","attempt":2})
}
fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    ensure!(
        dir.is_absolute() && dir.starts_with(std::env::temp_dir().canonicalize()?),
        "test Git directory must be disposable"
    );
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new("git");
    command.current_dir(dir);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    let result = command
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap())
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .arg("-c")
        .arg(format!("core.hooksPath={null}"))
        .args(args)
        .output()?;
    ensure!(
        result.status.success(),
        "Git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim_end().to_owned())
}

struct Fixture {
    runtime: CodingRuntime,
    artifacts: Arc<ArtifactStore>,
    execution: Arc<ExecutionService>,
    project: PathBuf,
    data: PathBuf,
    id: String,
    head: String,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let project = root.join("checkout Δ");
        let data = root.join("data");
        fs::create_dir(&project)?;
        fs::create_dir(&data)?;
        git(&project, &["init", "--initial-branch=main"])?;
        fs::write(project.join("story.txt"), "start\nend\n")?;
        fs::write(project.join("old.txt"), "move this\n")?;
        git(&project, &["add", "--", "story.txt", "old.txt"])?;
        git(&project, &["commit", "-m", "initial"])?;
        let head = git(&project, &["rev-parse", "HEAD"])?;
        let artifacts = Arc::new(ArtifactStore::open(data.join("cas"))?);
        let execution = Arc::new(ExecutionService::new(
            Arc::new(ExecutionStore::open(
                data.join("execution.sqlite3"),
                artifacts.clone(),
                4096,
            )?),
            "rust-coding",
        )?);
        let runtime = CodingRuntime::open(&data, artifacts.clone(), execution.clone())?;
        let row = runtime.discover(&project.join("story.txt"), &owner())?;
        ensure!(row["head_oid"] == head, "incorrect discovery: {row}");
        Ok(Self {
            runtime,
            artifacts,
            execution,
            project,
            data,
            id: field(&row, "repository_id").into(),
            head,
            _temp: temp,
        })
    }
    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.data.join("coding/coding.sqlite3"))?)
    }
    fn reopen(&self) -> Result<CodingRuntime> {
        CodingRuntime::open(&self.data, self.artifacts.clone(), self.execution.clone())
    }
    fn recipe(&self, name: &str, mode: &str, timeout: Duration) -> Result<()> {
        let mut recipe = CheckRecipe::new(
            name,
            vec![
                std::env::current_exe()?.to_string_lossy().into_owned(),
                "--ignored".into(),
                "--exact".into(),
                "coding_fixture_check_process".into(),
                "--nocapture".into(),
            ],
        );
        recipe
            .environment
            .insert("CODING_TEST_MODE".into(), mode.into());
        recipe.timeout = timeout;
        self.runtime.register_recipe(recipe)
    }
}

#[test]
#[ignore = "check subprocess in disposable repository"]
fn coding_fixture_check_process() {
    assert!(std::env::current_dir()
        .unwrap()
        .canonicalize()
        .unwrap()
        .starts_with(std::env::temp_dir().canonicalize().unwrap()));
    match std::env::var("CODING_TEST_MODE").as_deref() {
        Ok("pass") => {
            println!("check complete");
            eprintln!("diagnostic")
        }
        Ok("slow") => std::thread::sleep(Duration::from_secs(10)),
        Ok("edit") => {
            assert!(Path::new("story.txt").is_file());
            fs::write("story.txt", "check edited file\n").unwrap()
        }
        _ => (),
    }
}

#[test]
fn frozen_review_evidence_is_scoped_and_changes_block_approval() -> Result<()> {
    let f = Fixture::new()?;
    let service = &f.runtime;
    let scope = owner();
    let repo = &f.id;
    let sub = f.project.join("only this project");
    fs::create_dir(&sub)?;
    let prior = service.repository(repo)?;
    assert!(service
        .begin_review_observation(&sub, &scope, &sub)?
        .is_none());
    assert!(service
        .begin_review_observation(&f.project, &scope, &sub)?
        .is_none());
    assert_eq!(service.repository(repo)?, prior);
    assert_eq!(service.health()?["status"], "ok");
    assert_eq!(service.repositories()?.len(), 1);
    assert_eq!(service.branches(repo, true)?[0]["name"], "main");
    assert_eq!(service.commits(repo, "HEAD", 10)?[0]["subject"], "initial");
    assert!(service.commits(repo, "--all", 5).is_err());
    let initial = service.status(repo, &[])?;
    assert_eq!(initial["dirty"], false);
    let before = service
        .begin_review_observation(&f.project, &scope, &f.project)?
        .context("no observation")?;
    let unchanged = service.finish_review_observation(&before, "run_command", &json!({}))?;
    assert!(unchanged["review"].is_null());
    let file = f.project.join("story.txt");
    fs::write(&file, "start\ninsert\nend\n")?;
    fs::write(f.project.join("extra"), "unrelated")?;
    let after = service.finish_review_observation(
        &before,
        "apply_patch",
        &json!({"changes":[{"path":file}]}),
    )?;
    let review = &after["review"];
    let id = field(review, "review_id");
    assert_eq!(review["summary"]["files"], 1);
    assert_eq!(review["summary"]["origin"], "apply_patch");
    assert_eq!(review["summary"]["paths"], json!([":(literal)story.txt"]));
    assert!(service.review(id, &json!({"chat_id":"chat"})).is_err());
    assert_eq!(service.reviews(repo, &scope, 1)?[0]["review_id"], id);
    let files = service.project_files(id, &scope)?;
    assert_eq!(
        files[0]["hunks"][0]["lines"][1],
        json!({"kind":"add","newNo":2,"text":"insert"})
    );
    let finding = service.add_finding(
        id,
        &json!({"path":"story.txt","body":"Check line","line":2}),
        &scope,
    )?;
    assert_eq!(service.findings(id, &scope)?, vec![finding]);
    assert!(service
        .add_finding(id, &json!({"path":"extra","body":"wrong"}), &scope)
        .is_err());
    fs::write(f.project.join("extra"), "changed unrelated")?;
    assert_eq!(service.assert_current(id, &scope)?["state"], "open");
    fs::write(&file, "start\nedited\nend\n")?;
    assert!(service.approve(id, 1, &[], &scope).is_err());
    let reopened = f.reopen()?;
    assert_eq!(reopened.review(id, &scope)?["state"], "stale");
    assert_eq!(reopened.project_files(id, &scope)?, files);
    assert!(f
        .db()?
        .execute(
            "UPDATE coding_review SET patch_ref='' WHERE review_id=?",
            [id]
        )
        .is_err());
    assert!(f
        .db()?
        .execute("DELETE FROM coding_review_file WHERE review_id=?", [id])
        .is_err());
    assert!(f.db()?.execute("DELETE FROM coding_event", []).is_err());
    Ok(())
}

#[test]
fn interrupted_recipe_stops_the_batch_and_preserves_the_outcome() -> Result<()> {
    let f = Fixture::new()?;
    let coding = &f.runtime;
    let review = coding.start_review(&f.id, &json!({}), &owner())?;
    let id = field(&review, "review_id");
    f.recipe("must_not_run", "edit", Duration::from_secs(5))?;
    coding.register_recipe(CheckRecipe::new(
        "missing",
        vec![f
            .project
            .join("never-installed-fixture")
            .display()
            .to_string()],
    ))?;
    let manifest = json!({"review_id":id,"recipes":["missing","must_not_run"]});
    let early = coding.run_check_job(&manifest, &owner(), &|| true)?;
    assert_eq!(early["status"], "cancelled");
    assert_eq!(early["progress"]["current"], 0);
    assert_eq!(early["progress"]["total"], 2);
    assert_eq!(early["progress"]["passed"], false);
    assert!(coding.checks(id, &owner())?.is_empty());
    let checks = std::cell::Cell::new(0);
    let cancelled = coding.run_check_job(&manifest, &owner(), &|| {
        checks.set(checks.get() + 1);
        checks.get() == 2
    })?;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["progress"]["current"], 1);
    let reply = coding.run_check_job(&manifest, &owner(), &|| false)?;
    assert_eq!(reply["status"], "unknown_effect", "{reply}");
    let reference = field(&reply, "result_ref");
    let result: Value = serde_json::from_slice(&f.artifacts.read_bytes_scoped(reference, "chat")?)?;
    assert_eq!(result["status"], "unknown_effect");
    assert_eq!(result["checks"].as_array().unwrap().len(), 1);
    assert_eq!(result["checks"][0]["state"], "unknown_effect");
    assert_eq!(result["passed"], false);
    assert_eq!(coding.checks(id, &owner())?.len(), 2);
    assert_eq!(
        fs::read_to_string(f.project.join("story.txt"))?,
        "start\nend\n"
    );
    Ok(())
}

#[test]
fn recipe_checks_run_under_shared_execution_and_publish_scoped_job_results() -> Result<()> {
    let f = Fixture::new()?;
    let coding = &f.runtime;
    let review = coding.start_review(&f.id, &json!({}), &owner())?;
    let id = field(&review, "review_id");
    f.recipe("verify", "pass", Duration::from_secs(5))?;
    let required = vec!["verify".to_string()];
    assert!(coding.approve(id, 1, &required, &owner()).is_err());
    assert!(coding
        .run_check(id, "unknown", &owner(), &|| false)
        .is_err());
    let reply = coding.run_check_job(
        &json!({"review_id":id,"recipes":required}),
        &owner(),
        &|| false,
    )?;
    let artifact = field(&reply, "result_ref");
    let result: Value = serde_json::from_slice(&f.artifacts.read_bytes_scoped(artifact, "chat")?)?;
    assert_eq!(result["schema"], "variant1.coding-check-result.v1");
    assert_eq!(result["passed"], true, "{result}");
    assert_eq!(reply["progress"]["passed"], true);
    let run = &result["checks"][0];
    assert_eq!(run["state"], "passed");
    let output = String::from_utf8(
        f.artifacts
            .read_bytes_scoped(field(run, "log_ref"), "chat")?,
    )?;
    assert!(output.contains("check complete") && output.contains("diagnostic"));
    assert!(f.artifacts.read_bytes_scoped(artifact, "another").is_err());
    assert_eq!(
        coding.approve(id, 1, &required, &owner())?["state"],
        "approved"
    );
    f.recipe("edit", "edit", Duration::from_secs(5))?;
    let changed = coding.run_check(id, "edit", &owner(), &|| false)?;
    assert_eq!(changed["state"], "failed");
    assert_eq!(coding.review(id, &owner())?["state"], "stale");
    assert_eq!(coding.checks(id, &owner())?.len(), 2);
    Ok(())
}

#[test]
fn worktree_replay_and_reconciliation_preserve_uncommitted_or_owned_contents() -> Result<()> {
    let f = Fixture::new()?;
    let coding = &f.runtime;
    let owner = owner();
    let args = json!({"purpose":"Isolated test","expected_head_oid":f.head,"expected_repository_revision":1,"idempotency_key":"create"});
    let tree = coding.create_worktree(&f.id, &args, &owner)?;
    let id = field(&tree, "worktree_id");
    let root = Path::new(field(&tree, "root"));
    assert_eq!(tree["state"], "active");
    assert!(root.starts_with(f.data.join("coding/worktrees")));
    assert_eq!(tree["head_oid"], f.head);
    assert_eq!(coding.create_worktree(&f.id, &args, &owner)?, tree);
    assert!(coding
        .create_worktree(
            &f.id,
            &json!({"purpose":"different","idempotency_key":"create"}),
            &owner
        )
        .is_err());
    assert!(coding.worktree(id, &json!({"chat_id":"chat"})).is_err());
    assert_eq!(
        coding.discover(root, &tree["scope"])?["root"],
        f.project.to_str().unwrap()
    );
    assert!(coding
        .begin_review_observation(root, &owner, root)?
        .is_none());
    assert!(coding
        .begin_review_observation(root, &tree["scope"], root)?
        .is_some());
    assert_eq!(coding.stop_chat("chat")?["worktrees_preserved"], 1);
    fs::write(root.join("dirty.txt"), "keep me")?;
    let remove = json!({"expected_revision":tree["revision"],"expected_head_oid":tree["head_oid"],"idempotency_key":"remove"});
    let failure = coding.remove_worktree(id, &remove, &owner).unwrap_err();
    assert!(failure.to_string().contains("dirty"), "{failure}");
    assert_eq!(fs::read_to_string(root.join("dirty.txt"))?, "keep me");
    assert_eq!(coding.delete_chat("chat")?["worktrees_preserved"], 1);
    fs::remove_file(root.join("dirty.txt"))?;
    let reopened = f.reopen()?;
    assert_eq!(reopened.worktree(id, &owner)?, tree);
    let retired = reopened.remove_worktree(id, &remove, &owner)?;
    assert_eq!(retired["state"], "retired");
    assert_eq!(reopened.remove_worktree(id, &remove, &owner)?, retired);
    assert!(!root.exists());
    assert_eq!(reopened.worktrees(&f.id, None, true)?.len(), 1);
    assert_eq!(reopened.operations(&f.id, id, 10)?.len(), 2);
    assert_eq!(reopened.startup()?["errors"], json!([]));
    Ok(())
}

#[test]
fn only_an_exact_reviewed_head_can_be_fast_forwarded() -> Result<()> {
    let f = Fixture::new()?;
    let coding = &f.runtime;
    let scope = owner();
    let tree = coding.create_worktree(
        &f.id,
        &json!({"branch":"feature","idempotency_key":"feature"}),
        &scope,
    )?;
    let id = field(&tree, "worktree_id");
    let root = Path::new(field(&tree, "root"));
    fs::write(root.join("story.txt"), "feature\n")?;
    git(root, &["add", "--", "story.txt"])?;
    git(root, &["commit", "-m", "feature"])?;
    let oid = git(root, &["rev-parse", "HEAD"])?;
    let blocked = coding
        .remove_worktree(id, &json!({"expected_revision":tree["revision"]}), &scope)
        .unwrap_err();
    assert!(blocked.to_string().contains("unpushed"), "{blocked}");
    assert_eq!(coding.reconcile(&f.id)?[0]["head_oid"], oid);
    let cleanup = coding.delete_chat("chat")?;
    assert_eq!(cleanup["worktrees_preserved"], 1, "{cleanup}");
    assert!(cleanup["refusals"][0]["error"]
        .as_str()
        .unwrap()
        .contains("unpushed"));
    let review = coding.start_review(
        &f.id,
        &json!({"worktree_id":id,"target":"branch","base":"main","head":"feature"}),
        &scope,
    )?;
    let review_id = field(&review, "review_id");
    assert_eq!(review["head_oid"], oid);
    assert_eq!(review["base_oid"], f.head);
    let args = json!({"integration_root":f.project,"target_branch":"main","expected_target_oid":f.head,"expected_revision":2,"idempotency_key":"integrate"});
    assert!(coding
        .integrate_fast_forward(review_id, &args, &scope)
        .is_err());
    let approved = coding.approve(review_id, 1, &[], &scope)?;
    assert_eq!(approved["approved_head_oid"], oid);
    let integrated = coding.integrate_fast_forward(review_id, &args, &scope)?;
    assert_eq!(integrated["state"], "integrated");
    assert_eq!(git(&f.project, &["rev-parse", "HEAD"])?, oid);
    assert_eq!(
        coding.integrate_fast_forward(review_id, &args, &scope)?,
        integrated
    );
    let op = coding.operations(&f.id, id, 1)?.remove(0);
    assert_eq!(op["state"], "succeeded");
    assert_eq!(op["kind"], "review.integrate.ff");
    let db = f.db()?;
    db.execute(
        "UPDATE coding_review SET state='approved',revision=2 WHERE review_id=?",
        [review_id],
    )?;
    db.execute("UPDATE coding_operation SET state='running',after_oid='',result_json='{}' WHERE operation_id=?",[field(&op,"operation_id")])?;
    let repaired = f
        .reopen()?
        .integrate_fast_forward(review_id, &args, &scope)?;
    assert_eq!(repaired["state"], "integrated");
    let finished = coding.operations(&f.id, id, 1)?.remove(0);
    assert_eq!(finished["result"]["reconciled"], true);
    assert_eq!(finished["operation_id"], op["operation_id"]);
    assert_eq!(git(&f.project, &["rev-parse", "HEAD"])?, oid);
    Ok(())
}

#[test]
fn interrupted_checks_are_not_replayed_and_timeout_is_distinct_from_cancel() -> Result<()> {
    let f = Fixture::new()?;
    let review = f.runtime.start_review(&f.id, &json!({}), &owner())?;
    let id = field(&review, "review_id");
    f.recipe("slow", "slow", Duration::from_millis(150))?;
    let timed = f.runtime.run_check(id, "slow", &owner(), &|| false)?;
    assert_eq!(timed["state"], "failed", "{timed}");
    assert!(field(&timed, "diagnostic").contains("timed out"));
    f.recipe("abort", "slow", Duration::from_secs(10))?;
    let start = Instant::now();
    let stopped = f.runtime.run_check(id, "abort", &owner(), &|| {
        start.elapsed() > Duration::from_millis(450)
    })?;
    assert_eq!(stopped["state"], "cancelled", "{stopped}");
    assert!(start.elapsed() < Duration::from_secs(8));
    f.db()?.execute(
        "UPDATE coding_check_run SET state='running',completed_at=0 WHERE check_run_id=?",
        params![field(&stopped, "check_run_id")],
    )?;
    let reopened = f.reopen()?;
    assert_eq!(reopened.startup()?["checks_reconciled"], 1);
    assert_eq!(reopened.checks(id, &owner())?[1]["state"], "unknown_effect");
    assert_eq!(reopened.startup()?["checks_reconciled"], 0);
    Ok(())
}

#[test]
fn linked_worktree_recovery_respects_a_live_process_and_consumes_existing_receipts() -> Result<()> {
    let f = Fixture::new()?;
    let args = json!({"detach":true,"idempotency_key":"create-detached"});
    let created = f.runtime.create_worktree(&f.id, &args, &owner())?;
    let id = field(&created, "worktree_id");
    let db = f.db()?;
    db.execute(
        "UPDATE coding_worktree SET state='creating',head_oid='' WHERE worktree_id=?",
        [id],
    )?;
    db.execute("UPDATE coding_operation SET state='running',after_oid='' WHERE idempotency_key='create-detached'",[])?;
    let coding = f.reopen()?;
    assert_eq!(coding.startup()?["worktrees_reconciled"], 1);
    let active = coding.worktree(id, &owner())?;
    assert_eq!(active["state"], "detached");
    assert_eq!(coding.create_worktree(&f.id, &args, &owner())?, active);
    let cmd = json!({"argv":[std::env::current_exe()?,"--ignored","--exact","coding_fixture_check_process"],"environment":{"CODING_TEST_MODE":"slow"},"cwd":active["root"],"process_id":"owned"});
    let identity = json!({"kind":"chat","id":"chat","scope":active["scope"]});
    f.execution.start_process(&identity, &cmd, || false)?;
    let remove =
        json!({"expected_revision":active["revision"],"idempotency_key":"remove-detached"});
    let denied = coding.remove_worktree(id, &remove, &owner()).unwrap_err();
    assert!(denied.to_string().contains("process-owned"), "{denied}");
    f.execution.action(
        "process",
        "owned",
        &active["scope"],
        "stop",
        &json!({}),
        || false,
    )?;
    let retired = coding.remove_worktree(id, &remove, &owner())?;
    assert_eq!(retired["state"], "retired");
    db.execute(
        "UPDATE coding_worktree SET state='retiring',retired_at=0 WHERE worktree_id=?",
        [id],
    )?;
    db.execute("UPDATE coding_operation SET state='running',after_oid='' WHERE idempotency_key='remove-detached'",[])?;
    let reopened = f.reopen()?;
    assert_eq!(reopened.startup()?["worktrees_reconciled"], 1);
    assert_eq!(
        reopened.remove_worktree(id, &remove, &owner())?["state"],
        "retired"
    );
    let operations = reopened.operations(&f.id, id, 5)?;
    assert_eq!(operations.len(), 2);
    assert!(operations.iter().all(|v| v["state"] == "succeeded"));
    assert_eq!(operations[0]["result"]["reconciled"], true);
    Ok(())
}

#[test]
fn porcelain_tracks_byte_changes_renames_and_literal_file_names() -> Result<()> {
    let f = Fixture::new()?;
    let runtime = &f.runtime;
    let source = f.project.join("extra.txt");
    fs::write(&source, "snapshot one")?;
    let before = runtime.status(&f.id, &[])?;
    fs::write(&source, "snapshot two")?;
    let after = runtime.status(&f.id, &[])?;
    assert_ne!(before["fingerprint"], after["fingerprint"]);
    fs::write(f.project.join("story.txt"), "one\n")?;
    let tracked = runtime.status(&f.id, &[])?;
    fs::write(f.project.join("story.txt"), "two\n")?;
    assert_ne!(
        runtime.status(&f.id, &[])?["fingerprint"],
        tracked["fingerprint"]
    );
    #[cfg(unix)]
    let destination = "changed\\name\n.txt";
    #[cfg(windows)]
    let destination = "changed name.txt";
    git(&f.project, &["mv", "--", "old.txt", destination])?;
    let status = runtime.status(&f.id, &[])?;
    let rename = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["record_type"] == "renamed")
        .context("rename missing")?;
    assert_eq!(rename["path"], destination);
    assert_eq!(rename["original_path"], "old.txt");
    let staged = runtime.observe_diff(&f.id, &json!({"target":"staged"}), &owner())?;
    assert_eq!(staged["files"][0]["status"], "R");
    assert_eq!(staged["files"][0]["path"], destination);
    fs::write(f.project.join("raw.bin"), [0, 27, 255, 4])?;
    git(&f.project, &["add", "--", "raw.bin"])?;
    let review = runtime.start_review(&f.id, &json!({"target":"uncommitted"}), &owner())?;
    let id = field(&review, "review_id");
    fs::write(&source, "later bytes")?;
    let files = runtime.project_files(id, &owner())?;
    let binary = files
        .iter()
        .find(|row| row["path"] == "raw.bin")
        .context("binary diff missing")?;
    assert_eq!(binary["binary"], true);
    assert_eq!(binary["truncated"], true);
    assert!(binary["additions"].is_null());
    let untracked = files
        .iter()
        .find(|v| v["path"] == "extra.txt")
        .context("untracked file missing")?;
    assert_eq!(untracked["hunks"][0]["lines"][0]["text"], "snapshot two");
    assert_ne!(untracked["patch_ref"], review["patch_ref"]);
    Ok(())
}

#[test]
fn unattended_git_disallows_executable_repository_filters_and_ref_injection() -> Result<()> {
    let f = Fixture::new()?;
    let runtime = &f.runtime;
    let denied = runtime.create_worktree(&f.id, &json!({"branch":"--orphan"}), &owner());
    assert!(denied.is_err());
    assert!(runtime
        .create_worktree(&f.id, &json!({"base_ref":"--all"}), &owner())
        .is_err());
    assert!(runtime.operations(&f.id, "", 10)?.is_empty());
    let local = f.project.join(".git/config");
    let mut config = fs::read_to_string(&local)?;
    config.push_str("\n[filter \"fixture\"]\n\tclean = false\n");
    fs::write(local, config)?;
    fs::write(f.project.join(".gitattributes"), "*.txt filter=fixture\n")?;
    let error = runtime.status(&f.id, &[]).unwrap_err();
    assert!(error.to_string().contains("filters"), "{error}");
    Ok(())
}
