use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::execution::{AdmissionLimits, ExecutionService};
use variant1_runtime::execution_store::ExecutionStore;

const CHILD: &[&str] = &["--exact", "child_fixture", "--nocapture", "--ignored"];
const MODE: &str = "VARIANT1_EXECUTION_SERVICE_FIXTURE";

#[test]
#[ignore = "explicit Rust subprocess fixture for the service tests"]
fn child_fixture() {
    let Ok(mode) = env::var(MODE) else { return };
    let mut marker = OpenOptions::new()
        .create(true)
        .append(true)
        .open("attempts")
        .unwrap();
    writeln!(marker, "{mode}").unwrap();
    drop(marker);
    match mode.as_str() {
        "echo" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line).unwrap();
            writeln!(io::stdout(), "ECHO:{}", line.trim()).unwrap();
        }
        "report" => {
            io::stdout().write_all(b"stdout-data\n").unwrap();
            io::stderr().write_all(b"stderr-data\n").unwrap();
            process::exit(7);
        }
        "large" => {
            io::stdout().write_all(&vec![b'o'; 128 * 1024]).unwrap();
            io::stderr().write_all(&vec![b'e'; 128 * 1024]).unwrap();
        }
        "restart" => {
            if fs::read_to_string("attempts").unwrap().lines().count() == 1 {
                process::exit(1);
            }
        }
        "sleep" => thread::sleep(Duration::from_secs(20)),
        "launcher" => {
            let _child = Command::new(env::current_exe().unwrap())
                .args(CHILD)
                .env(MODE, "sleep")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            process::exit(8);
        }
        _ => panic!("unknown fixture"),
    }
    process::exit(0);
}

struct Runtime {
    service: Arc<ExecutionService>,
    root: TempDir,
}

fn owner() -> Value {
    json!({"kind":"chat","id":"chat","scope":{"chat_id":"chat","branch_id":"branch","kernel_generation":2}})
}

impl Runtime {
    fn open() -> Result<Self> {
        Self::limited(AdmissionLimits::default())
    }

    fn limited(limits: AdmissionLimits) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
        let store = Arc::new(ExecutionStore::open(
            root.path().join("execution.sqlite3"),
            artifacts,
            4096,
        )?);
        let service =
            Arc::new(ExecutionService::new(store, "rust-host")?.with_admission_limits(limits));
        Ok(Self { service, root })
    }

    fn args(&self, mode: &str) -> Value {
        let mut argv = vec![env::current_exe().unwrap().to_string_lossy().into_owned()];
        argv.extend(CHILD.iter().map(|arg| arg.to_string()));
        json!({"argv":argv,"cwd":self.root.path(),"environment":{(MODE):mode},
            "process_id":"p","terminal_id":"t","timeout":5.0})
    }

    fn call(&self, kind: &str, action: &str, args: Value) -> Result<Value> {
        let id = if kind == "process" { "p" } else { "t" };
        self.service
            .action(kind, id, &owner()["scope"], action, &args, || false)
    }

    fn wait(&self, kind: &str) -> Result<Value> {
        self.call(kind, "wait", json!({"timeout":5.0,"poll_interval_s":0.02}))
    }
    fn attempts(&self) -> Result<String> {
        Ok(fs::read_to_string(self.root.path().join("attempts"))?)
    }
    fn output(&self, kind: &str) -> Result<String> {
        let page = self.call(kind, "read", json!({}))?;
        Ok(page["frames"]
            .as_array()
            .context("missing output frames")?
            .iter()
            .map(|frame| frame["text"].as_str().unwrap())
            .collect())
    }
}

#[test]
fn bounded_receipt_replays_real_leader_status_and_data_without_launching_again() -> Result<()> {
    let rt = Runtime::open()?;
    let args = rt.args("report");
    for _ in 0..2 {
        let result = rt.service.run_bounded_process(&owner(), &args, || false)?;
        assert_eq!(result["schema"], "variant1.execution-bounded-result.v1");
        assert_eq!(result["process"]["exit_code"], 7);
        assert_eq!(result["process"]["state"], "exited");
        assert!(result["stdout"]
            .as_str()
            .unwrap()
            .ends_with("stdout-data\n"));
        assert_eq!(result["stderr"], "stderr-data\n");
        assert_eq!(result["truncated"], false);
        assert_eq!(result["timed_out"], false);
    }
    assert_eq!(rt.attempts()?, "report\n");
    assert!(rt
        .service
        .run_bounded_process(&owner(), &rt.args("sleep"), || false)
        .is_err());
    Ok(())
}

#[test]
fn bounded_projection_caps_bytes_without_losing_the_durable_output() -> Result<()> {
    let rt = Runtime::open()?;
    let mut args = rt.args("large");
    args["max_output_bytes"] = 1024.into();
    let result = rt.service.run_bounded_process(&owner(), &args, || false)?;
    assert_eq!(result["truncated"], true);
    assert_eq!(
        result["stdout"].as_str().unwrap().len() + result["stderr"].as_str().unwrap().len(),
        1024
    );
    assert!(result["output_cursor"].as_u64().unwrap() >= 256 * 1024);
    let page = rt.call(
        "process",
        "logs",
        json!({"max_bytes":524288,"max_frames":1000}),
    )?;
    assert_eq!(page["next_cursor"], result["output_cursor"]);
    assert_eq!(page["more"], false);
    Ok(())
}

#[test]
fn bounded_shutdown_distinguishes_timeout_from_cancellation() -> Result<()> {
    for cancel in [false, true] {
        let rt = Runtime::open()?;
        let mut args = rt.args("sleep");
        args["timeout"] = if cancel { 10.0 } else { 0.15 }.into();
        let start = Instant::now();
        let result = rt.service.run_bounded_process(&owner(), &args, || {
            cancel && start.elapsed() >= Duration::from_millis(150)
        })?;
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(result["process"]["state"], "terminated");
        assert_eq!(result["cancelled"], cancel);
        assert_eq!(result["timed_out"], !cancel);
        assert!(rt.service.store().live_ids_for_chat("chat")?.1.is_empty());
    }
    Ok(())
}

#[test]
fn descendant_after_launcher_exit_remains_owned_and_stoppable() -> Result<()> {
    let rt = Runtime::open()?;
    let result = rt
        .service
        .run_bounded_process(&owner(), &rt.args("launcher"), || false)?;
    assert_eq!(result["process"]["state"], "running");
    assert_eq!(result["process"]["exit_code"], 8);
    assert_eq!(result["process"]["health"]["leader_alive"], false);
    assert!(
        result["process"]["health"]["owned_descendant_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    let stopped = rt.call("process", "stop", json!({}))?;
    assert_eq!(stopped["state"], "terminated");
    assert_eq!(stopped["health"]["owned_descendant_count"], 0);
    assert_eq!(rt.call("process", "stop", json!({}))?, stopped);
    Ok(())
}

#[test]
fn terminal_retries_do_not_replay_the_startup_write() -> Result<()> {
    let rt = Runtime::open()?;
    let mut args = rt.args("echo");
    args["initial_input"] = "hello 東京\n".into();
    args["force_pipe_fallback"] = true.into();
    let started = rt.service.open_terminal(&owner(), &args, || false)?;
    assert_eq!(started["transport"], "pipe_fallback");
    assert_eq!(started["initial_input"]["state"], "queued");
    let ended = rt.wait("terminal")?;
    assert_eq!(ended["state"], "exited");
    let replay = rt.service.open_terminal(&owner(), &args, || false)?;
    assert_eq!(
        replay["initial_input"]["write_id"],
        started["initial_input"]["write_id"]
    );
    assert_eq!(replay["initial_input"]["state"], "written");
    assert_eq!(rt.attempts()?, "echo\n");
    assert!(rt.output("terminal")?.contains("ECHO:hello 東京"));
    args["initial_input"] = "new input\n".into();
    assert!(rt.service.open_terminal(&owner(), &args, || false).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn pty_resize_attachment_and_interactive_input_use_the_live_generation() -> Result<()> {
    let rt = Runtime::open()?;
    let active = rt
        .service
        .open_terminal(&owner(), &rt.args("echo"), || false)?;
    assert_eq!(active["transport"], "posix_pty");
    assert_eq!(active["capabilities"]["true_pty"], true);
    assert_eq!(rt.call("terminal", "detach", json!({}))?["attachments"], 0);
    assert_eq!(rt.call("terminal", "attach", json!({}))?["attachments"], 1);
    let size = rt.call("terminal", "resize", json!({"cols":90,"rows":46}))?;
    assert_eq!(size["supported"], true);
    assert_eq!(size["effective_cols"], 90);
    assert!(rt
        .call(
            "terminal",
            "write",
            json!({"data":"wrong\n","revision":active["revision"]})
        )
        .is_err());
    let queued = rt.call("terminal", "write", json!({"data":"interactive\n"}))?;
    assert_eq!(queued["state"], "queued");
    assert_eq!(rt.wait("terminal")?["state"], "exited");
    assert!(rt.output("terminal")?.contains("ECHO:interactive"));
    assert_eq!(
        rt.call("terminal", "input_status", json!({}))?[0]["state"],
        "written"
    );
    Ok(())
}

#[test]
fn process_actions_respect_exact_scope_and_operator_authority() -> Result<()> {
    let rt = Runtime::open()?;
    let record = rt
        .service
        .start_process(&owner(), &rt.args("echo"), || false)?;
    let wrong = json!({"chat_id":"chat","branch_id":"branch","kernel_generation":1});
    assert!(rt
        .service
        .action(
            "process",
            "p",
            &wrong,
            "write",
            &json!({"data":"bad\n"}),
            || false
        )
        .is_err());
    assert!(rt
        .service
        .action_for_chat("process", "p", "other", "stop", &json!({}), || false)
        .is_err());
    let healthy = rt.call(
        "process",
        "wait",
        json!({"condition":"healthy","timeout":0}),
    )?;
    assert_eq!(healthy["state"], "healthy");
    assert!(rt
        .call(
            "process",
            "write",
            json!({"data":"stale\n","revision":record["revision"]})
        )
        .is_err());
    rt.service.action_for_chat(
        "process",
        "p",
        "chat",
        "write",
        &json!({"data":"ok\n"}),
        || false,
    )?;
    assert_eq!(rt.wait("process")?["state"], "exited");
    assert!(rt.output("process")?.contains("ECHO:ok"));
    let inspected = rt.call("process", "inspect", json!({}))?;
    assert_eq!(inspected["input_writes"][0]["written_bytes"], 3);
    assert!(rt
        .call("process", "write", json!({"data":"late\n"}))
        .is_err());
    Ok(())
}

#[test]
fn backpressure_and_stop_settle_pending_input_before_shutdown() -> Result<()> {
    let rt = Runtime::open()?;
    rt.service
        .start_process(&owner(), &rt.args("sleep"), || false)?;
    rt.call("process", "write", json!({"data":"x".repeat(1024*1024)}))?;
    assert!(rt
        .call("process", "write", json!({"data":"another"}))
        .is_err());
    let stopped = rt.call("process", "stop", json!({}))?;
    assert_eq!(stopped["state"], "terminated");
    let latest = rt.call("process", "input_status", json!({}))?;
    assert!(matches!(
        latest[0]["state"].as_str(),
        Some("cancelled" | "partial" | "unknown_effect")
    ));
    assert_eq!(latest[0]["cancel_requested"], true);
    rt.service.shutdown()?;
    assert!(rt
        .service
        .open_terminal(&owner(), &rt.args("sleep"), || false)
        .is_err());
    Ok(())
}

#[test]
fn restart_policy_is_bounded_and_stopping_during_backoff_fences_relaunch() -> Result<()> {
    for stop in [false, true] {
        let rt = Runtime::open()?;
        let mut args = rt.args("restart");
        args["restart"] = "on_failure".into();
        args["max_attempts"] = 2.into();
        args["restart_delay_s"] = if stop { 5.0 } else { 0.01 }.into();
        rt.service.start_process(&owner(), &args, || false)?;
        if stop {
            let started = Instant::now();
            while rt.call("process", "refresh", json!({}))?["state"] != "restarting" {
                assert!(started.elapsed() < Duration::from_secs(3));
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                rt.call("process", "stop", json!({}))?["state"],
                "terminated"
            );
            assert_eq!(rt.attempts()?, "restart\n");
        } else {
            let ended = rt.wait("process")?;
            assert_eq!(ended["state"], "exited");
            assert_eq!(ended["attempt"], 2);
            assert_eq!(ended["exit_code"], 0);
            assert_eq!(rt.attempts()?, "restart\nrestart\n");
        }
    }
    Ok(())
}

#[test]
fn terminal_spawn_failure_and_cancelled_dispatch_keep_the_identity_reserved() -> Result<()> {
    let rt = Runtime::open()?;
    let mut args = rt.args("sleep");
    args["argv"] = json!([rt.root.path().join("missing")]);
    assert!(rt.service.open_terminal(&owner(), &args, || false).is_err());
    assert_eq!(
        rt.service.open_terminal(&owner(), &args, || false)?["state"],
        "failed"
    );
    let calls = AtomicUsize::new(0);
    assert!(rt
        .service
        .start_process(&owner(), &rt.args("sleep"), || calls
            .fetch_add(1, Ordering::SeqCst)
            >= 2)
        .is_err());
    assert_eq!(
        rt.service
            .start_process(&owner(), &rt.args("sleep"), || false)?["state"],
        "terminated"
    );
    Ok(())
}

#[test]
fn deleting_chat_cancels_pending_admission_and_disallows_future_effects() -> Result<()> {
    let rt = Runtime::open()?;
    let service = rt.service.clone();
    let args = rt.args("sleep");
    let gate = Arc::new(Barrier::new(2));
    let child_gate = gate.clone();
    let caller = thread::spawn(move || {
        let calls = AtomicUsize::new(0);
        service.start_process(&owner(), &args, || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                child_gate.wait();
                thread::sleep(Duration::from_millis(100));
            }
            false
        })
    });
    gate.wait();
    assert_eq!(rt.service.delete_chat("chat")?, 1);
    assert!(caller.join().unwrap().is_err());
    assert_eq!(
        rt.call("process", "refresh", json!({}))?["state"],
        "terminated"
    );
    assert!(rt
        .service
        .start_process(&owner(), &rt.args("report"), || false)
        .is_err());
    assert!(!rt.root.path().join("attempts").exists());
    Ok(())
}

fn http_health_probe(statuses: Value, response: &'static [u8]) -> Result<Value> {
    let rt = Runtime::open()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let mut args = rt.args("sleep");
    args["health_check"] =
        json!({"kind":"http","url":format!("http://{address}/health"),"statuses":statuses});
    rt.service.start_process(&owner(), &args, || false)?;
    let server = thread::spawn(move || -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e),
            }
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut buf = [0; 4096];
        let mut n = 0;
        while !buf[..n].ends_with(b"\r\n\r\n") {
            let bytes = stream.read(&mut buf[n..])?;
            assert!(bytes > 0);
            n += bytes;
        }
        assert!(buf[..n].starts_with(b"GET /health "));
        stream.write_all(response)?;
        Ok(())
    });
    let alive = rt.call(
        "process",
        "wait",
        json!({"condition":"healthy","timeout":0}),
    )?;
    server.join().unwrap()?;
    rt.service.shutdown()?;
    Ok(alive)
}

#[test]
fn http_health_check_observes_the_configured_status_without_following_redirects() -> Result<()> {
    let alive = http_health_probe(
        json!([302]),
        b"HTTP/1.1 302 Found\r\nLocation: /unused\r\nContent-Length: 0\r\n\r\n",
    )?;
    assert_eq!(alive["state"], "healthy");
    assert_eq!(alive["health"]["http_status"], 302);
    Ok(())
}

#[test]
fn http_health_check_normalizes_decimal_strings_without_broadening_the_list() -> Result<()> {
    let response = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
    let matched = http_health_probe(json!([" 204 ", 503]), response)?;
    assert_eq!(
        matched["recipe"]["health_check"]["statuses"],
        json!([204, 503])
    );
    assert_eq!(matched["state"], "healthy");
    assert_eq!(matched["health"]["http_status"], 204);
    let rejected = http_health_probe(json!(["503"]), response)?;
    assert_eq!(rejected["state"], "running");
    assert_eq!(rejected["health"]["http_status"], 204);
    assert_eq!(rejected["health"]["status"], "unhealthy");
    assert_eq!(http_health_probe(json!([]), response)?["state"], "healthy");
    Ok(())
}

#[test]
fn malformed_health_checks_never_reserve_or_start_a_process() -> Result<()> {
    let rt = Runtime::open()?;
    let mut args = rt.args("report");
    let url = "http://127.0.0.1:1/health";
    let mut invalid = vec![
        json!({"kind":"http"}),
        json!({"kind":"http","url":"file:///health"}),
        json!({"kind":"http","url":"http://127.0.0.1:0/"}),
        json!({"kind":"http","url":url,"request_timeout_s":"invalid"}),
        json!({"kind":"tcp"}),
        json!({"kind":"process","port":"1"}),
        json!({"kind":"tcp","port":"1","statuses":[204]}),
        json!({"kind":"other"}),
        json!({"statuses":[204]}),
    ];
    for statuses in [
        json!(503),
        json!("503"),
        json!(null),
        json!(false),
        json!({}),
        json!([204, "503.0"]),
        json!([true]),
        json!([null]),
        json!([204.5]),
        json!([99]),
        json!(["600"]),
        json!([""]),
        json!(["-1"]),
    ] {
        invalid.push(json!({"kind":"http","url":url,"statuses":statuses}));
    }
    for port in [
        json!(0),
        json!("65536"),
        json!(-1),
        json!("2.5"),
        json!(22.5),
        json!(true),
        json!([80]),
    ] {
        invalid.push(json!({"kind":"tcp","port":port}));
    }
    for check in invalid {
        args["health_check"] = check;
        assert!(
            rt.service.start_process(&owner(), &args, || false).is_err(),
            "accepted invalid check: {}",
            args["health_check"]
        );
    }
    assert!(rt
        .service
        .store()
        .list_for_chat("process", "chat", 1)?
        .is_empty());
    assert!(!rt.root.path().join("attempts").exists());
    rt.service.shutdown()?;
    Ok(())
}

#[test]
fn stored_health_checks_are_revalidated_without_rewriting_or_relaunching() -> Result<()> {
    let rt = Runtime::open()?;
    let store = rt.service.store();
    let mut recipe = rt.args("report");
    recipe["health_check"] = json!({"kind":"tcp","port":65535});
    let prior = store.reserve_process("p", &owner(), &recipe, "previous-instance")?;
    let mut saved = prior.record["recipe"].clone();
    let db = rusqlite::Connection::open(rt.root.path().join("execution.sqlite3"))?;
    let replace = |value: &Value| -> Result<()> {
        assert_eq!(
            db.execute(
                "UPDATE execution_process SET recipe_json=? WHERE process_id='p'",
                [value.to_string()]
            )?,
            1
        );
        Ok(())
    };
    saved["health_check"]["port"] = " 65535 ".into();
    replace(&saved)?;
    assert!(
        !store
            .reserve_process("p", &owner(), &recipe, "rust-host")?
            .fresh
    );
    for check in [
        json!({"kind":"tcp","port":0}),
        json!({"kind":"http","url":"http://127.0.0.1:1/","statuses":503}),
    ] {
        saved["health_check"] = check;
        replace(&saved)?;
        assert!(store.get("process", "p", None).is_err());
        assert!(rt
            .service
            .start_process(&owner(), &recipe, || false)
            .is_err());
        let retained: String = db.query_row(
            "SELECT recipe_json FROM execution_process WHERE process_id='p'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(retained, saved.to_string());
    }
    assert!(!rt.root.path().join("attempts").exists());
    replace(&prior.record["recipe"])?;
    rt.service.shutdown()?;
    Ok(())
}

#[test]
fn python_health_metadata_survives_fencing_and_scoped_history_without_replay() -> Result<()> {
    let rt = Runtime::open()?;
    let store = rt.service.store();
    let db = rusqlite::Connection::open(rt.root.path().join("execution.sqlite3"))?;
    let mut prior = owner();
    prior["scope"]["worktree_id"] = "previous-worktree".into();
    let recipe = json!({"argv":["fixture-only"],"cwd":rt.root.path()});
    let neighbor = store.reserve_process("neighbor", &owner(), &recipe, "rust-host")?;
    let other = json!({"kind":"chat","id":"other","scope":{"chat_id":"other"}});
    store.reserve_process("private", &other, &recipe, "rust-host")?;
    let mut originals = Vec::new();
    for (id, state, ignored, check) in [
        (
            "pending",
            "starting",
            "port",
            json!({"kind":"process","port":1}),
        ),
        ("default", "exited", "statuses", json!({"statuses":[204]})),
        (
            "tcp",
            "failed",
            "statuses",
            json!({"kind":"tcp","port":5,"statuses":[200]}),
        ),
        (
            "http",
            "terminated",
            "host",
            json!({"kind":"http","url":"https://unused.invalid/","host":"unused"}),
        ),
    ] {
        let saved = store.reserve_process(id, &prior, &recipe, "python")?;
        let mut legacy = saved.record["recipe"].clone();
        legacy["health_check"] = check;
        let bytes = serde_json::to_string_pretty(&legacy)?;
        assert_eq!(
            db.execute(
                "UPDATE execution_process SET state=?,recipe_json=? WHERE process_id=?",
                rusqlite::params![state, bytes, id],
            )?,
            1
        );
        originals.push((id, ignored, legacy, bytes));
    }
    assert!(store.get("process", "pending", None).is_err());
    let reconcile = || {
        store.reconcile_stale_backends_with(
            "rust-host",
            |pid, _| json!({"pid":pid,"exists":false}),
            |_, _| panic!("no owned process"),
        )
    };
    assert_eq!(reconcile()?["processes"], json!(["pending"]));
    assert_eq!(reconcile()?["processes"], json!([]));
    let fenced = store.get_for_chat("process", "pending", "chat")?;
    assert_eq!(fenced["state"], "unknown_effect");
    assert_eq!(fenced["recovery"]["status"], "ownership_unconfirmed");
    assert_eq!(fenced["recovery"]["automatic_restart_suppressed"], true);
    assert!(store.has_live_worktree_owner_with("previous-worktree", |_, _| panic!())?);
    assert_eq!(store.get("process", "neighbor", None)?, neighbor.record);
    let records = store.list_for_chat("process", "chat", 10)?;
    assert_eq!(records.len(), originals.len() + 1);
    assert!(!records.iter().any(|row| row["id"] == "private"));
    for (id, ignored, mut legacy, bytes) in originals {
        assert_eq!(store.get_for_chat("process", id, "chat")?["recipe"], legacy);
        assert!(store.get_for_chat("process", id, "other").is_err());
        assert!(store
            .reserve_process(id, &prior, &legacy, "rust-host")
            .is_err());
        legacy["health_check"]
            .as_object_mut()
            .unwrap()
            .remove(ignored);
        assert!(store
            .reserve_process(id, &prior, &legacy, "rust-host")
            .is_err());
        let retained: String = db.query_row(
            "SELECT recipe_json FROM execution_process WHERE process_id=?",
            [id],
            |row| row.get(0),
        )?;
        assert_eq!(retained, bytes);
    }
    rt.service.shutdown()
}

#[test]
fn python_health_metadata_cannot_mask_invalid_active_options_or_current_launches() -> Result<()> {
    let rt = Runtime::open()?;
    let store = rt.service.store();
    let db = rusqlite::Connection::open(rt.root.path().join("execution.sqlite3"))?;
    let mut recipe = json!({"argv":["fixture-only"],"cwd":rt.root.path()});
    store.reserve_process("p", &owner(), &recipe, "python")?;
    let reconcile = || {
        store.reconcile_stale_backends_with(
            "rust-host",
            |_, _| panic!("invalid or current recipe must not be probed"),
            |_, _| panic!("no owned process"),
        )
    };
    for check in [
        json!({"kind":"tcp","port":0,"statuses":[200]}),
        json!({"kind":"http","url":"https://unused.invalid/","statuses":503,"port":1}),
        json!({"kind":"other","port":1}),
    ] {
        recipe["health_check"] = check;
        db.execute(
            "UPDATE execution_process SET recipe_json=?,state='starting' WHERE process_id='p'",
            [recipe.to_string()],
        )?;
        assert!(store.get("process", "p", None).is_err());
        assert_eq!(reconcile()?["processes"], json!(["p"]));
        let records = store.list_for_chat("process", "chat", 10)?;
        assert_eq!(records.len(), 1);
        let isolated = &records[0];
        assert_eq!(isolated["state"], "unknown_effect");
        assert_eq!(isolated["recipe_status"], "unsupported_health_check");
        assert!(isolated["recipe"].is_null());
        assert_eq!(isolated["recovery"]["controllable"], false);
        assert_eq!(isolated["recovery"]["automatic_restart_suppressed"], true);
        assert!(store.get("process", "p", None).is_err());
        assert!(store
            .reserve_process("p", &owner(), &recipe, "rust-host")
            .is_err());
        assert_eq!(reconcile()?["processes"], json!([]));
        let retained: String = db.query_row(
            "SELECT recipe_json FROM execution_process WHERE process_id='p'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(retained, recipe.to_string());
        db.execute(
            "UPDATE execution_process SET state='exited' WHERE process_id='p'",
            [],
        )?;
        assert!(store.get("process", "p", None).is_err());
    }
    let neighbor = store.reserve_process(
        "neighbor",
        &owner(),
        &json!({"argv":["other"],"cwd":rt.root.path()}),
        "rust-host",
    )?;
    let rows = store.list_for_chat("process", "chat", 10)?;
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&neighbor.record));
    assert!(store.list_for_chat("process", "other", 10)?.is_empty());
    assert!(store
        .reserve_process(
            "p",
            &owner(),
            &json!({"argv":["fixture-only"],"cwd":rt.root.path()}),
            "rust-host"
        )
        .is_err());
    recipe["health_check"] = json!({"kind":"process","port":1});
    db.execute(
        "UPDATE execution_process SET recipe_json=?,state='starting',backend_instance_id='rust-host' WHERE process_id='p'",
        [recipe.to_string()],
    )?;
    assert_eq!(reconcile()?["processes"], json!([]));
    assert!(store.get("process", "p", None).is_err());
    assert!(store
        .reserve_process("new", &owner(), &recipe, "rust-host")
        .is_err());
    assert!(store.get("process", "new", None).is_err());
    rt.service.shutdown()
}

#[test]
fn limits_admit_only_fresh_capacity_and_always_check_replay_identity() -> Result<()> {
    let rt = Runtime::limited(AdmissionLimits {
        total: Some(2),
        per_chat: Some(1),
    })?;
    let first = rt.args("sleep");
    let mut second = rt.args("sleep");
    second["force_pipe_fallback"] = true.into();
    let other = json!({"kind":"chat","id":"next","scope":{"chat_id":"next"}});
    let third = json!({"kind":"chat","id":"third","scope":{"chat_id":"third"}});
    let original = rt.service.start_process(&owner(), &first, || false)?;
    let denied = rt
        .service
        .open_terminal(&owner(), &second, || false)
        .unwrap_err();
    assert_eq!(denied.to_string(), "execution admission limit reached");
    assert!(rt.service.store().get("terminal", "t", None).is_err());
    let terminal = rt.service.open_terminal(&other, &second, || false)?;
    assert_eq!(
        terminal["id"],
        rt.service.open_terminal(&other, &second, || false)?["id"]
    );
    assert_eq!(
        original["pid"],
        rt.service.start_process(&owner(), &first, || false)?["pid"]
    );
    assert!(rt.service.start_process(&other, &first, || false).is_err());
    let mut new = rt.args("sleep");
    new["process_id"] = "new".into();
    assert!(rt
        .service
        .start_process(&third, &new, || false)
        .unwrap_err()
        .to_string()
        .contains("limit"));
    assert!(rt.service.store().get("process", "new", None).is_err());
    rt.call("process", "stop", json!({}))?;
    assert_eq!(
        rt.service.start_process(&third, &new, || false)?["state"],
        "running"
    );
    assert_eq!(
        rt.service.start_process(&owner(), &first, || false)?["state"],
        "terminated"
    );
    rt.service.shutdown()?;
    Ok(())
}

#[test]
fn terminal_detach_remains_available_after_exit_but_stale_revision_cannot_detach() -> Result<()> {
    let rt = Runtime::open()?;
    let mut args = rt.args("echo");
    args["force_pipe_fallback"] = true.into();
    rt.service.open_terminal(&owner(), &args, || false)?;
    let attached = rt.call("terminal", "attach", json!({}))?;
    thread::sleep(Duration::from_millis(140));
    rt.call("terminal", "write", json!({"data":"wake\n"}))?;
    let exited = rt.wait("terminal")?;
    assert_eq!(exited["state"], "exited");
    assert!(rt
        .call(
            "terminal",
            "detach",
            json!({"expected_revision":attached["revision"]})
        )
        .is_err());
    let detached = rt.call(
        "terminal",
        "detach",
        json!({"expected_revision":exited["revision"]}),
    )?;
    assert_eq!(
        detached["attachments"].as_i64(),
        exited["attachments"].as_i64().map(|n| n - 1)
    );
    assert_eq!(detached["state"], "exited");
    assert!(rt.call("terminal", "attach", json!({})).is_err());
    Ok(())
}

#[test]
fn health_wait_deadline_and_cancellation_discard_unfinished_http_probes() -> Result<()> {
    for cancel in [false, true] {
        let rt = Runtime::open()?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let mut args = rt.args("sleep");
        args["health_check"] = json!({
            "kind":"http", "url":format!("http://{address}/stall"), "request_timeout_s":5
        });
        let before = rt.service.start_process(&owner(), &args, || false)?;
        let accepted = std::cell::RefCell::new(None);
        let start = Instant::now();
        let outcome = rt.service.action(
            "process",
            "p",
            &owner()["scope"],
            "wait",
            &json!({"condition":"healthy","timeout":if cancel {0.0} else {0.25}}),
            || {
                if accepted.borrow().is_none() {
                    if let Ok((stream, _)) = listener.accept() {
                        *accepted.borrow_mut() = Some(stream);
                    }
                }
                cancel && accepted.borrow().is_some()
            },
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        if cancel {
            assert_eq!(outcome.unwrap_err().to_string(), "execution wait cancelled");
        } else {
            assert_eq!(outcome?["state"], "running");
        }
        let mut stream = accepted
            .into_inner()
            .context("health probe never started")?;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        drop(stream);
        let after = rt.call("process", "refresh", json!({}))?;
        assert_eq!(after["state"], "running");
        assert_eq!(after["health"], before["health"]);
        assert_eq!(after["revision"], before["revision"]);
        rt.service.shutdown()?;
    }
    Ok(())
}

#[test]
fn one_shot_tcp_health_probe_uses_the_current_owned_process() -> Result<()> {
    let rt = Runtime::open()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let mut args = rt.args("sleep");
    args["health_check"] =
        json!({"kind":"tcp","host":"127.0.0.1","port":listener.local_addr()?.port().to_string()});
    let started = rt.service.start_process(&owner(), &args, || false)?;
    assert_eq!(
        started["recipe"]["health_check"]["port"],
        listener.local_addr()?.port()
    );
    let checked = rt.call(
        "process",
        "wait",
        json!({"condition":"healthy","timeout":0}),
    )?;
    assert_eq!(checked["state"], "healthy");
    assert_eq!(checked["health"]["kind"], "tcp");
    assert_eq!(checked["health"]["port"], listener.local_addr()?.port());
    rt.service.shutdown()?;
    Ok(())
}

#[test]
fn cancelled_controls_cannot_change_owned_children_after_admission() -> Result<()> {
    let rt = Runtime::open()?;
    let process = rt
        .service
        .start_process(&owner(), &rt.args("sleep"), || false)?;
    let mut args = rt.args("sleep");
    args["force_pipe_fallback"] = true.into();
    let terminal = rt.service.open_terminal(&owner(), &args, || false)?;
    for (kind, id, action, args) in [
        ("process", "p", "write", json!({"data":"must not arrive"})),
        ("process", "p", "signal", json!({"name":"kill"})),
        ("process", "p", "stop", json!({})),
        ("terminal", "t", "resize", json!({"cols":170,"rows":46})),
        ("terminal", "t", "detach", json!({})),
        ("terminal", "t", "close", json!({})),
    ] {
        let checks = AtomicUsize::new(0);
        let error = rt
            .service
            .action(kind, id, &owner()["scope"], action, &args, || {
                checks.fetch_add(1, Ordering::SeqCst) > 0
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "execution action cancelled");
    }
    for (kind, before) in [("process", process), ("terminal", terminal)] {
        let after = rt.call(kind, "inspect", json!({}))?;
        assert_eq!(after["state"], "running");
        assert_eq!(after["input_writes"], json!([]));
        assert_eq!(after["revision"], before["revision"]);
        assert_eq!(after["attachments"], before["attachments"]);
        assert_eq!(after["dimensions"], before["dimensions"]);
    }
    rt.service.shutdown()?;
    Ok(())
}
