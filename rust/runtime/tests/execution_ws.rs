use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::cell::Cell;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::execution::ExecutionService;
use variant1_runtime::execution_store::ExecutionStore;
use variant1_runtime::execution_ws::{dispatch, handles, needs_project, rejected};

const MODE: &str = "VARIANT1_EXECUTION_WS_TEST";

#[test]
#[ignore = "isolated subprocess for execution WebSocket tests"]
fn ws_fixture() {
    let Ok(mode) = env::var(MODE) else { return };
    match mode.as_str() {
        "hold" => thread::sleep(Duration::from_secs(30)),
        "restart" => {
            let first = Path::new("first-attempt");
            if first.exists() {
                thread::sleep(Duration::from_secs(30));
            } else {
                fs::write(first, b"started").unwrap();
            }
        }
        "copy" => {
            let mut bytes = [0; 4096];
            let mut input = io::stdin().lock();
            let mut output = io::stdout().lock();
            while let Ok(n @ 1..) = input.read(&mut bytes) {
                output.write_all(&bytes[..n]).unwrap();
                output.flush().unwrap();
            }
        }
        "echo" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line).unwrap();
            writeln!(io::stdout(), "echo:{}", line.trim()).unwrap();
        }
        "output" => io::stdout().write_all(&vec![b'x'; 300_000]).unwrap(),
        _ => panic!("unknown fixture"),
    }
}

fn argv() -> Value {
    json!([
        env::current_exe().unwrap(),
        "--exact",
        "ws_fixture",
        "--ignored",
        "--nocapture"
    ])
}

fn launch(mode: &str, terminal: bool) -> Value {
    let mut payload = json!({"chat_id":"A","request_id":"open","environment":{(MODE):mode}});
    if terminal {
        payload["type"] = "terminal:open".into();
        payload["argv"] = argv();
        payload["force_pipe_fallback"] = true.into();
    } else {
        payload["type"] = "process:start".into();
        payload["command"] = argv();
    }
    payload
}

struct Host {
    service: ExecutionService,
    project: PathBuf,
    root: TempDir,
}

impl Host {
    fn open() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let project = root.path().join("project");
        fs::create_dir_all(project.join("sub"))?;
        let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
        let store = Arc::new(ExecutionStore::open(
            root.path().join("execution.sqlite3"),
            artifacts,
            8192,
        )?);
        let service = ExecutionService::new(store, "runtime")?;
        Ok(Self {
            service,
            project,
            root,
        })
    }

    fn send(&self, message: &Value) -> Result<Value> {
        dispatch(&self.service, message, "A", &self.project, &|| false)
    }

    fn request(&self, name: &str, mut fields: Value) -> Result<Value> {
        fields["chat_id"] = "A".into();
        fields["request_id"] = " ticket ".into();
        fields["type"] = name.into();
        let reply = self.send(&fields)?;
        assert_eq!(reply["chat_id"], "A");
        assert_eq!(reply["request_id"], "ticket");
        assert!(reply["error"].is_null(), "{reply}");
        if name == "execution:get" {
            assert_eq!(reply["type"], "execution:snapshot");
            assert_eq!(reply["schema"], "variant1.execution-snapshot.v1");
            return Ok(reply);
        }
        let (family, op) = name.split_once(':').unwrap();
        assert_eq!(reply["type"], format!("{family}:accepted"));
        assert_eq!(reply["operation"], op);
        assert_eq!(reply["schema"], "variant1.execution-command.v1");
        assert_eq!(reply["result"]["chat_id"], "A");
        Ok(reply["result"].clone())
    }

    fn seed(&self, id: &str, owner: Value) -> Result<()> {
        self.service.store().reserve_process(
            id,
            &owner,
            &json!({"argv":["fixture"],"cwd":self.project}),
            "old",
        )?;
        Ok(())
    }
}

fn owner(chat: &str, generation: u64) -> Value {
    json!({"kind":"chat","id":chat,"scope":{"chat_id":chat,"kernel_generation":generation,
           "catalog_release_id":format!("release-{generation}")}})
}

fn guarded(record: &Value, ty: &str) -> Value {
    let (kind, operation) = ty.split_once(':').unwrap();
    let mut message = json!({
        "type":ty,"chat_id":"A","request_id":"guard",
        (format!("{kind}_id")):record["id"],
        "expected_revision":record["revision"],"expected_pid":record["pid"],
    });
    match operation {
        "write" => message["data"] = "line 東京\n".into(),
        "signal" => message["name"] = "interrupt".into(),
        "stop" | "close" => message["force"] = true.into(),
        _ => {}
    }
    message
}

#[test]
fn guarded_controls_reject_malformed_nonmatching_or_mixed_input_before_effects() -> Result<()> {
    let host = Host::open()?;
    let terminal = host.request("terminal:open", launch("hold", true))?;
    let process = host.request("process:start", launch("hold", false))?;
    let check = |message: &Value, reason: &str| -> Result<()> {
        let reply = host.send(message)?;
        assert_eq!(reply["reason_code"], reason, "{reply}");
        assert_eq!(reply["request_id"], "guard");
        assert!(reply["result"].is_null());
        Ok(())
    };
    for (record, ty) in [
        (&terminal, "terminal:write"),
        (&terminal, "terminal:signal"),
        (&terminal, "terminal:close"),
        (&process, "process:stop"),
        (&process, "process:signal"),
    ] {
        for field in ["expected_pid", "expected_revision"] {
            let mut message = guarded(record, ty);
            message.as_object_mut().unwrap().remove(field);
            check(&message, "ExecutionValidationError")?;
            for invalid in [
                Value::Null,
                json!(false),
                json!(0),
                json!(-1),
                json!(2.0),
                json!("2"),
                json!(u64::MAX),
            ] {
                message[field] = invalid;
                check(&message, "ExecutionValidationError")?;
            }
            let value = &guarded(record, ty)[field];
            message[field] = json!(value.as_u64().unwrap() + 1);
            check(&message, "ExecutionConflict")?;
        }
        let mut message = guarded(record, ty);
        if ty.ends_with("signal") {
            message["name"] = "kill".into();
        } else if ty.ends_with("write") {
            message["data_base64"] = "AQ==".into();
        } else {
            message["force"] = false.into();
        }
        check(&message, "ExecutionValidationError")?;
        let mut foreign = guarded(record, ty);
        foreign["chat_id"] = "B".into();
        let denied = dispatch(&host.service, &foreign, "B", &host.project, &|| false)?;
        assert_eq!(denied["reason_code"], "ExecutionScopeMismatch");
    }
    for invalid in [
        "no ending",
        "x\nmore\n",
        "x\r\n",
        "a\0b\n",
        "a\u{1b}b\n",
        "a\u{2028}b\n",
    ] {
        let mut message = guarded(&terminal, "terminal:write");
        message["data"] = invalid.into();
        check(&message, "ExecutionValidationError")?;
    }
    let mut launch = launch("hold", false);
    launch["request_id"] = "guard".into();
    launch["expected_pid"] = process["pid"].clone();
    check(&launch, "ExecutionValidationError")?;
    let mut ambiguous = guarded(&terminal, "terminal:close");
    ambiguous["process_id"] = process["id"].clone();
    check(&ambiguous, "ExecutionValidationError")?;
    let snapshot = host.request("execution:get", json!({"expected_pid":null}))?;
    for (record, rows) in [(&terminal, "terminals"), (&process, "processes")] {
        assert_eq!(snapshot[rows].as_array().unwrap().len(), 1);
        assert_eq!(snapshot[rows][0]["revision"], record["revision"]);
        assert_eq!(snapshot[rows][0]["state"], "running");
    }
    assert!(host
        .service
        .store()
        .input_receipts("terminal", terminal["id"].as_str().unwrap())?
        .is_empty());
    host.request(
        "terminal:read",
        json!({"terminal_id":terminal["id"],"expected_pid":null}),
    )?;
    host.request(
        "process:logs",
        json!({"process_id":process["id"],"expected_revision":0}),
    )?;
    Ok(())
}

#[test]
fn direct_input_never_falls_back_to_an_unguarded_write_or_pipe() -> Result<()> {
    let host = Host::open()?;
    let pipe = host.request("terminal:open", launch("hold", true))?;
    let mut keys = guarded(&pipe, "terminal:write");
    keys["input_mode"] = "keys".into();
    keys["data"] = "x".into();
    for missing in [
        &[][..],
        &["expected_revision"],
        &["expected_pid"],
        &["expected_pid", "expected_revision"],
    ] {
        let mut message = keys.clone();
        for name in missing {
            message.as_object_mut().unwrap().remove(*name);
        }
        assert_eq!(host.send(&message)?["type"], "terminal:rejected");
    }
    let snapshot = host.request("terminal:get", json!({"terminal_id":pipe["id"]}))?;
    assert_eq!(snapshot["revision"], pipe["revision"]);
    assert_eq!(snapshot["input_writes"], json!([]));
    assert_eq!(
        host.send(&guarded(&pipe, "terminal:close"))?["type"],
        "terminal:accepted"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn guarded_pty_keys_and_reviewed_paste_chain_exact_revisions() -> Result<()> {
    let host = Host::open()?;
    let mut fixture = launch("copy", true);
    fixture["force_pipe_fallback"] = false.into();
    let opened = host.request("terminal:open", fixture)?;
    assert_eq!(opened["capabilities"]["true_pty"], true);
    let mut keys = guarded(&opened, "terminal:write");
    keys["input_mode"] = "keys".into();
    keys["data"] = "\x1b[A".into();
    let mut bad = keys.clone();
    bad["data"] = "\x1b]52;hidden\x07".into();
    assert_eq!(host.send(&bad)?["type"], "terminal:rejected");
    let written = host.send(&keys)?;
    assert_eq!(written["type"], "terminal:accepted");
    assert_eq!(host.send(&keys)?["reason_code"], "ExecutionConflict");
    let mut paste = guarded(&written["result"], "terminal:write");
    paste["input_mode"] = "paste".into();
    paste["data"] = "first\rsecond\r".into();
    assert_eq!(host.send(&paste)?["type"], "terminal:rejected");
    paste["approved"] = true.into();
    let pasted = host.send(&paste)?;
    assert_eq!(pasted["type"], "terminal:accepted");
    assert_eq!(
        pasted["result"]["input_writes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(host.send(&paste)?["reason_code"], "ExecutionConflict");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let page = host.request("terminal:read", json!({"terminal_id":opened["id"]}))?;
        let text = page["frames"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["text"].as_str())
            .collect::<String>();
        if text.contains("first") && text.contains("second") {
            break;
        }
        ensure!(
            Instant::now() < until,
            "synthetic fixture did not receive the paste"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        host.send(&guarded(&pasted["result"], "terminal:close"))?["type"],
        "terminal:accepted"
    );
    Ok(())
}

#[test]
fn guarded_terminal_input_is_consumed_once_and_receipts_chain() -> Result<()> {
    let host = Host::open()?;
    host.request("terminal:open", launch("copy", true))?;
    let snapshot = host.request("execution:get", json!({}))?;
    assert_eq!(snapshot["guarded_controls"], true);
    let opened = &snapshot["terminals"][0];
    let message = guarded(opened, "terminal:write");
    let barrier = Barrier::new(2);
    let submit = || {
        barrier.wait();
        host.send(&message)
    };
    let replies = thread::scope(|scope| {
        let other = scope.spawn(submit);
        [submit().unwrap(), other.join().unwrap().unwrap()]
    });
    let accepted = replies
        .iter()
        .find(|v| v["type"] == "terminal:accepted")
        .context("no accepted input")?;
    assert_eq!(
        replies
            .iter()
            .filter(|v| v["reason_code"] == "ExecutionConflict")
            .count(),
        1
    );
    let first = &accepted["result"];
    assert_eq!(first["pid"], opened["pid"]);
    assert_eq!(first["revision"], opened["revision"].as_i64().unwrap() + 1);
    assert_eq!(first["input_writes"].as_array().unwrap().len(), 1);
    let mut next = guarded(first, "terminal:write");
    next["data"] = "second\r".into();
    let result = host.send(&next)?;
    let second = &result["result"];
    assert_eq!(second["input_writes"].as_array().unwrap().len(), 2);
    assert_eq!(host.send(&next)?["reason_code"], "ExecutionConflict");
    assert_eq!(
        host.send(&guarded(first, "terminal:close"))?["reason_code"],
        "ExecutionConflict"
    );
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let page = host.request("terminal:read", json!({"terminal_id":opened["id"]}))?;
        let text = page["frames"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["text"].as_str())
            .collect::<String>();
        if text.contains("second\r") {
            assert_eq!(text.matches("line 東京\n").count(), 1);
            assert_eq!(text.matches("second\r").count(), 1);
            break;
        }
        ensure!(
            Instant::now() < end,
            "owned fixture did not receive both writes"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let close = guarded(second, "terminal:close");
    assert_eq!(host.send(&close)?["result"]["state"], "terminated");
    assert_eq!(host.send(&close)?["reason_code"], "ExecutionConflict");
    Ok(())
}

#[test]
fn guarded_commit_rechecks_the_locked_revision_and_rolls_back_late_cancellation() -> Result<()> {
    let host = Host::open()?;
    let opened = host.request("terminal:open", launch("hold", true))?;
    let id = opened["id"].as_str().unwrap();
    let fields = json!({"terminal_id":id});
    let calls = Cell::new(0);
    let stale = dispatch(
        &host.service,
        &guarded(&opened, "terminal:close"),
        "A",
        &host.project,
        &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                host.request("terminal:attach", fields.clone()).unwrap();
            }
            false
        },
    )?;
    assert_eq!(stale["reason_code"], "ExecutionConflict");
    let current = host.request("terminal:get", fields.clone())?;
    assert_eq!(current["state"], "running");
    for action in ["terminal:write", "terminal:signal", "terminal:close"] {
        calls.set(0);
        let rejected = dispatch(
            &host.service,
            &guarded(&current, action),
            "A",
            &host.project,
            &|| {
                calls.set(calls.get() + 1);
                calls.get() == 4
            },
        )?;
        assert_eq!(rejected["reason_code"], "cancelled", "{action} {rejected}");
        let unchanged = host.request("terminal:get", fields.clone())?;
        assert_eq!(unchanged["revision"], current["revision"]);
        assert_eq!(unchanged["input_writes"], json!([]));
        assert_eq!(unchanged["state"], "running");
    }
    assert_eq!(
        host.send(&guarded(&current, "terminal:close"))?["result"]["state"],
        "terminated"
    );
    Ok(())
}

#[test]
fn guarded_stop_and_interrupt_cannot_cross_an_owned_restart() -> Result<()> {
    let host = Host::open()?;
    let mut recipe = launch("restart", false);
    recipe["restart"] = "always".into();
    recipe["max_attempts"] = 2.into();
    recipe["restart_delay_s"] = 0.03.into();
    let first = host.request("process:start", recipe)?;
    let fields = json!({"process_id":first["id"]});
    let end = Instant::now() + Duration::from_secs(6);
    let current = loop {
        let row = host.request("process:get", fields.clone())?;
        if row["attempt"] == 2 && row["state"] == "running" {
            break row;
        }
        ensure!(Instant::now() < end, "fixture did not restart");
        thread::sleep(Duration::from_millis(10));
    };
    for ty in ["process:stop", "process:signal"] {
        assert_eq!(
            host.send(&guarded(&first, ty))?["reason_code"],
            "ExecutionConflict"
        );
        let mut old_revision = guarded(&current, ty);
        old_revision["expected_revision"] = first["revision"].clone();
        assert_eq!(
            host.send(&old_revision)?["reason_code"],
            "ExecutionConflict"
        );
    }
    let stop = guarded(&current, "process:stop");
    let stopped = host.send(&stop)?;
    assert_eq!(stopped["result"]["state"], "terminated");
    assert_eq!(host.send(&stop)?["reason_code"], "ExecutionConflict");
    Ok(())
}

#[test]
fn guarded_interrupt_receipts_identify_the_exact_owned_child_and_are_not_replayed() -> Result<()> {
    let host = Host::open()?;
    for terminal in [false, true] {
        let family = if terminal { "terminal" } else { "process" };
        let opened = host.send(&launch("hold", terminal))?;
        let record = &opened["result"];
        let signal = guarded(record, &format!("{family}:signal"));
        let ack = host.send(&signal)?;
        assert_eq!(ack["type"], format!("{family}:accepted"));
        let result = &ack["result"];
        assert_eq!(result["pid"], record["pid"]);
        assert_eq!(result["revision"], record["revision"].as_i64().unwrap() + 1);
        assert_eq!(result["signal_receipt"]["signal"], "interrupt");
        assert_eq!(
            result["signal_receipt"][format!("{family}_id")],
            record["id"]
        );
        assert_eq!(result["signal_receipt"]["accepted"], cfg!(unix));
        assert_eq!(host.send(&signal)?["reason_code"], "ExecutionConflict");
    }
    Ok(())
}

#[test]
fn only_known_requests_dispatch_and_mutations_require_correlation() -> Result<()> {
    let host = Host::open()?;
    for route in [
        "execution:get",
        "terminal:open",
        "terminal:get",
        "terminal:read",
        "terminal:write",
        "terminal:signal",
        "terminal:attach",
        "terminal:detach",
        "terminal:resize",
        "terminal:close",
        "process:start",
        "process:get",
        "process:write",
        "process:signal",
        "process:logs",
        "process:stop",
        "process:wait",
    ] {
        assert!(handles(route));
        let reply = host.send(&json!({"type":route,"chat_id":"A"}))?;
        let mutation = !matches!(
            route,
            "execution:get" | "terminal:get" | "terminal:read" | "process:get" | "process:logs"
        );
        assert_eq!(
            reply["error"] == "request_id is required",
            mutation,
            "{route}: {reply}"
        );
    }
    for name in [
        "process:terminate",
        "terminal:wait",
        "execution:open",
        "process:start:",
        "terminal:logs",
        "",
    ] {
        assert!(!handles(name));
        assert!(host.send(&json!({"type":name,"chat_id":"A"})).is_err());
    }
    let wrong = json!({"type":"process:start","request_id":format!("  {} ","猫".repeat(700)),"chat_id":" B "});
    let response = host.send(&wrong)?;
    assert_eq!(
        response,
        rejected(
            &wrong,
            "execution_chat_unknown",
            "execution chat does not exist"
        )?
    );
    assert_eq!(response["request_id"], "猫".repeat(512));
    assert_eq!(response["chat_id"], "B");
    let missing = host.send(&json!({"type":"execution:get"}))?;
    assert_eq!(
        missing,
        json!({"type":"execution:rejected","schema":"variant1.execution-snapshot.v1","chat_id":"",
        "request_id":"","reason_code":"execution_chat_id_required","error":"chat_id is required"})
    );
    assert!(host.request("execution:get", json!({}))?["events"]
        .as_array()
        .unwrap()
        .is_empty());
    Ok(())
}

#[test]
fn starts_use_pinned_project_and_ignore_supplied_authority_and_identity() -> Result<()> {
    let host = Host::open()?;
    let mut msg = launch("hold", false);
    msg["scope"] = owner("B", 4)["scope"].clone();
    msg["owner"] = owner("B", 4);
    msg["process_id"] = "injected".into();
    msg["argv"] = json!(["bad"]);
    msg["cwd"] = "sub".into();
    msg["environment"]["NUMBER"] = 7.into();
    let process = host.request("process:start", msg)?;
    assert_ne!(process["id"], "injected");
    assert_eq!(process["owner"]["id"], "A");
    assert_eq!(process["owner"]["scope"]["kernel_generation"], 0);
    assert_eq!(process["recipe"]["argv"], argv());
    assert_eq!(process["recipe"]["environment"]["NUMBER"], "7");
    assert!(Path::new(process["recipe"]["cwd"].as_str().unwrap()).ends_with("project/sub"));
    let stopped = host.request("process:stop", json!({"process_id":process["id"]}))?;
    assert_eq!(stopped["state"], "terminated");
    let mut terminal = launch("hold", true);
    terminal["terminal_id"] = "injected".into();
    terminal["initial_input"] = "injected".into();
    let opened = host.request("terminal:open", terminal)?;
    assert_ne!(opened["id"], "injected");
    assert!(opened["initial_input"].is_null());
    assert!(Path::new(opened["cwd"].as_str().unwrap()).ends_with("project"));
    assert_eq!(opened["dimensions"], json!({"cols":120,"rows":30}));
    host.request("terminal:close", json!({"terminal_id":opened["id"]}))?;
    let mut bad = launch("hold", false);
    bad["cwd"] = "missing".into();
    assert_eq!(host.send(&bad)?["type"], "process:rejected");
    bad["cwd"] = "sub".into();
    bad["command"] = "not argv".into();
    assert_eq!(host.send(&bad)?["type"], "process:rejected");
    bad["shell"] = "false".into();
    assert_eq!(host.send(&bad)?["type"], "process:rejected");
    Ok(())
}

#[test]
fn absolute_launch_directory_survives_a_missing_bound_project() -> Result<()> {
    let host = Host::open()?;
    fs::remove_dir(host.project.join("sub"))?;
    fs::remove_dir(&host.project)?;
    let alternate = host.root.path().join("alternate");
    fs::create_dir(&alternate)?;
    for terminal in [false, true] {
        let mut message = launch("hold", terminal);
        let family = if terminal { "terminal" } else { "process" };
        for cwd in [
            Value::Null,
            json!(""),
            json!("../alternate"),
            json!("~someone/sub"),
        ] {
            message["cwd"] = cwd;
            assert!(needs_project(&message));
            assert_eq!(host.send(&message)?["type"], format!("{family}:rejected"));
        }
        message["cwd"] = json!("~/sub");
        assert!(!needs_project(&message));
        message["cwd"] = json!(alternate.join("absent"));
        assert!(!needs_project(&message));
        assert_eq!(host.send(&message)?["type"], format!("{family}:rejected"));
        message["cwd"] = json!(alternate);
        assert!(!needs_project(&message));
        let kind = if terminal {
            "terminal:open"
        } else {
            "process:start"
        };
        let row = host.request(kind, message)?;
        let cwd = if terminal {
            &row["cwd"]
        } else {
            &row["recipe"]["cwd"]
        };
        assert_eq!(
            Path::new(cwd.as_str().unwrap()).canonicalize()?,
            alternate.canonicalize()?
        );
        if terminal {
            host.request("terminal:close", json!({"terminal_id":row["id"]}))?;
        } else {
            host.request("process:stop", json!({"process_id":row["id"]}))?;
        }
    }
    assert!(!needs_project(&json!({"type":"execution:get"})));
    Ok(())
}

#[test]
fn operator_controls_each_prior_generation_only_within_its_exact_chat() -> Result<()> {
    let host = Host::open()?;
    let start = |chat: &str, generation, id: &str| {
        host.service.start_process(&owner(chat,generation),
        &json!({"argv":argv(),"environment":{(MODE):"hold"},"cwd":host.project,"process_id":id}),||false)
    };
    start("A", 1, "first")?;
    start("A", 9, "second")?;
    start("B", 1, "foreign")?;
    for op in ["get", "logs", "write", "signal", "stop", "wait"] {
        let response = host.send(
            &json!({"type":format!("process:{op}"),"chat_id":"A","request_id":"r",
            "scope":owner("B",1)["scope"],"process_id":"foreign","data":"ignored"}),
        )?;
        assert_eq!(response["type"], "process:rejected");
        assert_eq!(response["reason_code"], "ExecutionScopeMismatch");
    }
    let stopped = host.request(
        "process:stop",
        json!({"process_id":"first","revision":321,"kernel_generation":9}),
    )?;
    assert_eq!(stopped["state"], "terminated");
    assert_eq!(stopped["owner"]["scope"]["kernel_generation"], 1);
    assert_eq!(
        host.request("process:get", json!({"process_id":"second"}))?["state"],
        "running"
    );
    assert_eq!(
        host.service
            .store()
            .get_for_chat("process", "foreign", "B")?["state"],
        "running"
    );
    let msg = json!({"type":"process:get","chat_id":"A","process_id":"absent"});
    assert_eq!(host.send(&msg)?["reason_code"], "ExecutionNotFound");
    Ok(())
}

#[test]
fn execution_history_is_cursor_bounded_and_recovery_is_scoped_before_projection() -> Result<()> {
    let mut host = Host::open()?;
    host.seed("one", owner("A", 1))?;
    host.seed(
        "two",
        json!({"kind":"goal","id":"g","scope":{"chat_id":"A","goal_id":"g"}}),
    )?;
    host.seed("foreign", owner("B", 1))?;
    host.seed(
        "wrong_owner",
        json!({"kind":"chat","id":"B","scope":{"chat_id":"A"}}),
    )?;
    host.seed("unscoped", json!({"kind":"goal","id":"g","scope":{}}))?;
    let recovery = host.service.store().reconcile_stale_backends("runtime")?;
    host.service = host.service.with_recovery_report(recovery);
    let snapshot = host.request("execution:get", json!({"after_sequence":-1,"limit":1}))?;
    assert_eq!(snapshot["events"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["events"][0]["entity"]["id"], "one");
    assert_eq!(snapshot["scope"]["chat_id"], "A");
    assert_eq!(snapshot["processes"].as_array().unwrap().len(), 2);
    let recovered = snapshot["recovery"]["processes"].as_array().unwrap();
    assert_eq!(recovered.len(), 2);
    assert!(recovered.iter().all(|v| v == "one" || v == "two"));
    let cursor = snapshot["cursor"].as_i64().unwrap();
    for index in 0..501 {
        host.service.store().record_action(
            "process",
            "one",
            "fixture.event",
            &json!({"index":index}),
        )?;
    }
    let page = host.request(
        "execution:get",
        json!({"after_sequence":cursor,"limit":5000}),
    )?;
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.len(), 500);
    assert_eq!(events[0]["entity"]["id"], "two");
    assert!(events
        .iter()
        .all(|row| matches!(row["entity"]["id"].as_str(), Some("one" | "two"))));
    assert_eq!(events.last().unwrap()["sequence"], page["cursor"]);
    let next = host.request("execution:get", json!({"after_sequence":page["cursor"]}))?;
    assert!(!next["events"].as_array().unwrap().is_empty());
    let empty = host.request("execution:get", json!({"after_sequence":next["cursor"]}))?;
    assert_eq!(empty["cursor"], next["cursor"]);
    assert_eq!(empty["events"], json!([]));
    Ok(())
}

#[test]
fn terminal_input_resize_attach_and_output_are_authorized_before_effects() -> Result<()> {
    let host = Host::open()?;
    let opened = host.request("terminal:open", launch("echo", true))?;
    let id = &opened["id"];
    let fields = json!({"terminal_id":id});
    let attached = host.request("terminal:attach", fields.clone())?;
    assert_eq!(
        attached["attachments"].as_i64(),
        Some(opened["attachments"].as_i64().unwrap() + 1)
    );
    let detached = host.request("terminal:detach", fields.clone())?;
    assert_eq!(detached["attachments"], opened["attachments"]);
    let resized = host.request("terminal:resize", json!({"terminal_id":id,"cols":140}))?;
    assert_eq!(resized["dimensions"], opened["dimensions"]);
    let data = json!({"type":"terminal:write","chat_id":"B","request_id":"deny","terminal_id":id,"data":"denied\n"});
    let rejected = dispatch(&host.service, &data, "B", &host.project, &|| false)?;
    assert_eq!(rejected["type"], "terminal:rejected");
    let wrote = host.request(
        "terminal:write",
        json!({"terminal_id":id,"data":"allowed\n"}),
    )?;
    assert_eq!(wrote["input_writes"].as_array().unwrap().len(), 1);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let status = host.request("terminal:get", fields.clone())?;
        if status["state"] == "exited" {
            assert_eq!(status["input_writes"][0]["state"], "written");
            break;
        }
        ensure!(Instant::now() < end, "terminal failed to exit");
        thread::sleep(Duration::from_millis(10));
    }
    let page = host.request("terminal:read", fields)?;
    let output = page["frames"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["text"].as_str())
        .collect::<String>();
    assert!(output.contains("echo:allowed"));
    assert!(!output.contains("denied"));
    Ok(())
}

#[test]
fn logs_and_signals_return_bounded_pages_and_real_receipts() -> Result<()> {
    let host = Host::open()?;
    let process = host.request("process:start", launch("output", false))?;
    let id = &process["id"];
    let exited = host.request("process:wait", json!({"process_id":id,"timeout":5}))?;
    assert_eq!(exited["state"], "exited");
    let first = host.request("process:logs", json!({"process_id":id}))?;
    assert_eq!(first["next_cursor"], 262144);
    assert_eq!(first["more"], true);
    let next = host.request(
        "process:logs",
        json!({"process_id":id,"after_cursor":262144,"max_bytes":11}),
    )?;
    assert_eq!(next["next_cursor"], 262155);
    for terminal in [true, false] {
        let record = host.send(&launch("hold", terminal))?;
        let kind = if terminal { "terminal" } else { "process" };
        let id = &record["result"]["id"];
        let key = format!("{kind}_id");
        let result = host.request(
            &format!("{kind}:signal"),
            json!({(key.clone()):id,"name":"kill"}),
        )?;
        let receipt = &result["signal_receipt"];
        assert_eq!(receipt[&key], *id);
        assert_eq!(receipt["accepted"], true);
        assert_eq!(receipt["effect"], "unverified");
    }
    Ok(())
}

#[test]
fn cancellation_fences_launch_and_aborts_wait_without_stopping_an_owned_process() -> Result<()> {
    let host = Host::open()?;
    let launch = launch("hold", false);
    let cancelled = dispatch(&host.service, &launch, "A", &host.project, &|| true)?;
    assert_eq!(cancelled["reason_code"], "cancelled");
    assert_eq!(
        host.request("execution:get", json!({}))?["processes"],
        json!([])
    );
    let record = host.send(&launch)?;
    let id = &record["result"]["id"];
    let wait = json!({"type":"process:wait","chat_id":"A","request_id":"wait","process_id":id,"timeout":99});
    let start = Instant::now();
    let reply = dispatch(&host.service, &wait, "A", &host.project, &|| {
        start.elapsed() > Duration::from_millis(40)
    })?;
    assert_eq!(reply["type"], "process:rejected");
    assert_eq!(reply["reason_code"], "cancelled");
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(
        host.request("process:get", json!({"process_id":id}))?["state"],
        "running"
    );
    let mut write = json!({"type":"process:write","request_id":"w","chat_id":"A","process_id":id,"data":"input"});
    write["data_base64"] = "AA==".into();
    let accepted = host.send(&write)?;
    assert_eq!(accepted["type"], "process:accepted");
    assert_eq!(
        accepted["result"]["input_writes"].as_array().unwrap().len(),
        1
    );
    Ok(())
}

#[test]
#[ignore = "requires the backend CPython environment"]
fn python_websocket_responder_replays_real_snapshot_and_log_pages_identically() -> Result<()> {
    let host = Host::open()?;
    let record = host.request("process:start", launch("output", false))?;
    let id = record["id"].as_str().context("missing process id")?;
    let wait = host.request("process:wait", json!({"process_id":id,"timeout":5}))?;
    assert_eq!(wait["state"], "exited");
    let messages = json!([
        {"type":"execution:get","request_id":" test ","chat_id":"A"},
        {"type":"process:get","request_id":"query","chat_id":"A","process_id":id},
        {"type":"process:logs","chat_id":"A","process_id":id,"after_cursor":10,"max_bytes":100},
        {"type":"process:stop","chat_id":"A","process_id":id},
        {"type":"terminal:get","chat_id":"A","terminal_id":"missing"},
        {"type":"execution:get","chat_id":""}
    ]);
    let expected = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|msg| host.send(msg))
        .collect::<Result<Vec<_>>>()?;
    let Host { service, root, .. } = host;
    drop(service);
    let backend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let script = r#"
import asyncio, json, sys
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
from execution_hosts import ExecutionRepository
from artifacts import ContentAddressedArtifactStore
import ws_execution
store=ExecutionRepository("execution.sqlite3",artifact_store=ContentAddressedArtifactStore("artifacts"),live_spool_bytes=8192)
runtime=SimpleNamespace(repository=store,recovery_report={},processes=SimpleNamespace(
    get=store.get_process,input_status=lambda _:[],
    logs=lambda identity,**kwargs:store.read_output("process",identity,**kwargs)))
srv=SimpleNamespace(require_runtime=lambda:SimpleNamespace(execution=runtime,sessions=SimpleNamespace(has_session=lambda chat:chat=="A")))
handlers={}
def register(*names):
    return lambda func:handlers.update({name:func for name in names})
ws_execution.register(register)
replies=[]
async def send(reply):
    replies.append(reply)
async def run():
    for msg in json.loads(sys.argv[2]):
        await handlers[msg["type"]](srv,SimpleNamespace(send_json=send),None,msg)
asyncio.run(run())
print(json.dumps(replies))
"#;
    let output = Command::new(python)
        .args(["-I", "-B", "-c", script])
        .arg(backend)
        .arg(messages.to_string())
        .current_dir(root.path())
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let replies: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    assert_eq!(replies.len(), expected.len());
    for (actual, mut expected) in replies.iter().zip(expected) {
        if expected["type"] == "execution:snapshot" {
            assert_eq!(
                expected.as_object_mut().unwrap().remove("guarded_controls"),
                Some(Value::Bool(true))
            );
        }
        assert_eq!(actual, &expected);
    }
    Ok(())
}

#[test]
fn retired_execution_owner_rejects_reopen_replay_and_new_requests_after_recovery() -> Result<()> {
    let host = Host::open()?;
    let direct = launch("hold", false);
    let terminal = launch("hold", true);
    host.request("process:start", direct.clone())?;
    host.request("terminal:open", terminal.clone())?;
    let mut second = launch("hold", false);
    second["chat_id"] = "B".into();
    second["request_id"] = "other".into();
    let other = dispatch(&host.service, &second, "B", &host.project, &|| false)?;
    assert_eq!(other["type"], "process:accepted");
    assert!(host.service.delete_chat(" A ").is_err());
    assert_eq!(host.service.delete_chat("A")?, 2);
    assert_eq!(host.service.delete_chat("A")?, 0);
    let (terminals, processes) = host.service.store().live_ids_for_chat("A")?;
    assert!(terminals.is_empty() && processes.is_empty());
    assert_eq!(host.service.store().live_ids_for_chat("B")?.1.len(), 1);
    let snapshot = json!({"type":"execution:get","chat_id":"A","request_id":"refresh"});
    for req in [&direct, &terminal, &snapshot] {
        assert_eq!(host.send(req)?["reason_code"], "execution_chat_unknown");
    }
    host.service.shutdown()?;
    let Host {
        project,
        root,
        service,
    } = host;
    drop(service);
    let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
    let store = Arc::new(ExecutionStore::open(
        root.path().join("execution.sqlite3"),
        artifacts,
        8192,
    )?);
    let service = ExecutionService::new(store, "recovered")?;
    assert_eq!(service.delete_chat("A")?, 0);
    let owner = json!({"kind":"chat","id":"A","scope":{"chat_id":"A"}});
    let request = json!({"argv":argv(),"cwd":project,"environment":{(MODE):"hold"}});
    assert!(service
        .open_terminal(&owner, &request, || false)
        .unwrap_err()
        .to_string()
        .contains("retired"));
    assert!(service
        .start_process(&owner, &request, || false)
        .unwrap_err()
        .to_string()
        .contains("retired"));
    for req in [&direct, &terminal, &snapshot] {
        assert_eq!(
            dispatch(&service, req, "A", &project, &|| false)?["reason_code"],
            "execution_chat_unknown"
        );
    }
    second["request_id"] = "new-b".into();
    assert_eq!(
        dispatch(&service, &second, "B", &project, &|| false)?["type"],
        "process:accepted"
    );
    service.shutdown()?;
    Ok(())
}
