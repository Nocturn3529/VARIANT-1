use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::commands::{error_code, run_command_descriptor, Commands};
use variant1_runtime::execution::ExecutionService;
use variant1_runtime::execution_store::ExecutionStore;
use variant1_runtime::files::Files;

const MODE: &str = "VARIANT1_COMMAND_FIXTURE";
const KEY: &str = "$variant1_handle";

#[test]
#[ignore = "subprocess for execution command tests"]
fn command_fixture() {
    let Ok(mode) = env::var(MODE) else { return };
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open("launches")
        .unwrap();
    writeln!(file, "{mode}").unwrap();
    drop(file);
    match mode.as_str() {
        "fail" => {
            writeln!(
                io::stdout(),
                "out:{}:{}",
                env::var("TERM").unwrap(),
                env::var("COUNT").unwrap()
            )
            .unwrap();
            writeln!(io::stderr(), "err").unwrap();
            process::exit(7)
        }
        "echo" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line).unwrap();
            writeln!(io::stdout(), "ECHO:{}", line.trim()).unwrap();
        }
        "unicode" => {
            io::stdout()
                .write_all("猫".repeat(100_001).as_bytes())
                .unwrap();
            io::stderr()
                .write_all("λ".repeat(50_001).as_bytes())
                .unwrap();
        }
        "hold" => thread::sleep(Duration::from_secs(30)),
        _ => panic!("unknown command fixture"),
    }
}

fn owner(chat: &str, branch: &str) -> Value {
    json!({"kind":"chat","id":chat,"scope":{"chat_id":chat,"branch_id":branch}})
}

fn origin(chat: &str) -> Value {
    json!({"chat_id":chat,"execution_id":"cell-a","kernel_generation":1,"outer_tool_call_id":"outer"})
}

fn dispatch() -> Value {
    json!({"schema":"variant1.remote-handle-dispatch.v1","ref_id":"cap_test",
        "handler_revision":"variant1.remote-handle-dispatch-handler.v3","catalog_release_id":"test",
        "category_id":"","slot_id":"execution","slot_version":1,"mount_revision":1})
}

struct Host {
    commands: Commands,
    service: Arc<ExecutionService>,
    root: TempDir,
}

impl Host {
    fn open() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
        let store = Arc::new(ExecutionStore::open(
            root.path().join("execution.sqlite3"),
            artifacts,
            8192,
        )?);
        let service = Arc::new(ExecutionService::new(store, "rust-host")?);
        fs::create_dir(root.path().join("project"))?;
        let commands = Commands::new(
            service.clone(),
            &root.path().join("project"),
            &owner("a", "main"),
            &origin("a"),
            &dispatch(),
        )?;
        Ok(Self {
            commands,
            service,
            root,
        })
    }

    fn project(&self) -> std::path::PathBuf {
        self.root.path().join("project")
    }

    fn run(&self, args: &Value) -> Result<Value> {
        self.commands.run_command(args, &|| false)
    }

    fn invoke(&self, handle: &Value, method: &str, args: Value) -> Result<Value> {
        self.commands
            .dispatch(&call(handle, method, args), &|| false)
    }
}

fn fixture(mode: &str, child: &str) -> Result<Value> {
    Ok(json!({"mode":mode,"command":env::current_exe()?,
        "argv":["--exact","command_fixture","--nocapture","--ignored"],
        "environment":{(MODE):child,"COUNT":11},"idempotency_key":" original "}))
}

fn call(handle: &Value, method: &str, arguments: Value) -> Value {
    let data = &handle[KEY];
    let mut identity = json!({});
    for key in ["service", "kind", "id", "generation", "revision"] {
        identity[key] = data[key].clone();
    }
    json!({"handle":identity,"method":method,"arguments":arguments})
}

#[test]
fn once_preserves_nonzero_result_and_reuses_receipt_across_check_changes() -> Result<()> {
    let host = Host::open()?;
    let mut args = fixture("once", "fail")?;
    let result = host.run(&args)?;
    assert_eq!(result["schema"], "variant1.command-result.v1");
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["ok"], false);
    assert_eq!(result["stderr"], "err\n");
    assert!(result["stdout"]
        .as_str()
        .unwrap()
        .ends_with("out:dumb:11\n"));
    assert!(result["text"]
        .as_str()
        .unwrap()
        .contains("\nshell: exact argv\n"));
    assert_eq!(result["cwd_within_project"], true);
    let handle = &result["process"];
    let payload = &handle[KEY];
    let expected = format!("proc_{:x}", Sha256::digest(b"process\0chat\0a\0original"));
    assert_eq!(payload["id"], expected);
    assert_eq!(payload["service"], "execution");
    assert_eq!(payload["kind"], "process");
    assert_eq!(payload["metadata"]["cell_origin"], origin("a"));
    assert_eq!(payload["metadata"]["state"], "exited");
    assert_eq!(
        payload["metadata"]["output_cursor"],
        result["output_cursor"]
    );
    assert_eq!(payload["_dispatch"], dispatch());
    assert_eq!(
        payload["methods"]["schema"],
        "variant1.remote-handle-methods.v1"
    );
    assert_eq!(payload["methods"]["items"].as_array().unwrap().len(), 7);
    assert_eq!(host.invoke(handle, "inspect", json!({}))?["exit_code"], 7);
    args["check"] = "yes".into();
    let err = host.run(&args).unwrap_err();
    assert!(err.to_string().contains("exit: 7"));
    args["environment"]["COUNT"] = 12.into();
    assert!(host
        .run(&args)
        .unwrap_err()
        .to_string()
        .contains("reserved"));
    assert_eq!(
        fs::read_to_string(host.project().join("launches"))?,
        "fail\n"
    );
    Ok(())
}

#[test]
fn host_only_variables_stay_literal_in_tool_paths() -> Result<()> {
    const CHILD: &str = "VARIANT1_TEST_PATH_EXPANSION";
    if env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir()?;
        let mut child = Command::new(env::current_exe()?);
        child
            .args([
                "--exact",
                "host_only_variables_stay_literal_in_tool_paths",
                "--nocapture",
            ])
            .current_dir(root.path())
            .env_clear()
            .env("TMPDIR", root.path())
            .env("TEMP", root.path())
            .env("TMP", root.path())
            .env(CHILD, "visible")
            .env("VARIANT1_SECRETSTORE_KEY", "private-marker")
            .env("variant1_Rust_sample", "private-marker");
        #[cfg(windows)]
        child.env("SystemRoot", env::var_os("SystemRoot").unwrap());
        assert!(child.status()?.success());
        return Ok(());
    }
    let host = Host::open()?;
    let artifacts = Arc::new(ArtifactStore::open(host.root.path().join("files"))?);
    let files = Files::new(host.project(), artifacts, "a")?;
    let cases = [
        ("$VARIANT1_SECRETSTORE_KEY", "$VARIANT1_SECRETSTORE_KEY"),
        ("${variant1_Rust_sample}", "${variant1_Rust_sample}"),
        #[cfg(windows)]
        ("%VARIANT1_SECRETSTORE_KEY%", "%VARIANT1_SECRETSTORE_KEY%"),
        ("$VARIANT1_TEST_PATH_EXPANSION", "visible"),
    ];
    fs::write(host.project().join("private-marker"), b"private-marker")?;
    for (expression, expected) in cases {
        fs::write(host.project().join(expected), b"readable")?;
        let reply = files.read_file(&json!({"path":expression}))?;
        assert_eq!(reply["result"], "readable");
        assert!(!reply.to_string().contains("private-marker"));
        let error = host
            .run(&json!({"cwd": expression, "command": "unused"}))
            .unwrap_err();
        assert!(error.to_string().contains(expected));
        assert!(!format!("{error:#}").contains("private-marker"));
    }
    Ok(())
}

#[test]
fn shell_runs_from_project_relative_or_explicit_outside_directory() -> Result<()> {
    let host = Host::open()?;
    fs::create_dir(host.project().join("out"))?;
    let script = if cfg!(windows) {
        "Write-Output 'shell-test'"
    } else {
        "printf shell-test"
    };
    let args = json!({"command":script,"cwd":"./project/out","timeout":"5"});
    let result = host.run(&args)?;
    assert_eq!(result["ok"], true);
    assert_eq!(result["stdout"].as_str().unwrap().trim(), "shell-test");
    assert_eq!(result["cwd_within_project"], true);
    assert!(Path::new(result["cwd"].as_str().unwrap()).ends_with("project/out"));
    let result = host.run(&json!({"command":script,"cwd":".."}))?;
    assert_eq!(result["cwd_within_project"], false);
    assert!(result["text"]
        .as_str()
        .unwrap()
        .contains("outside active project"));
    assert!(host
        .run(&json!({"command":script,"cwd":"missing"}))
        .is_err());
    Ok(())
}

#[test]
fn clipping_counts_characters_and_keeps_full_output_cursor() -> Result<()> {
    let host = Host::open()?;
    let result = host.run(&fixture("once", "unicode")?)?;
    assert_eq!(result["truncated"], true);
    assert!(result["stdout"]
        .as_str()
        .unwrap()
        .contains("猫\n… output truncated …\n猫"));
    assert_eq!(
        result["stderr"],
        format!(
            "{}\n… output truncated …\n{}",
            "λ".repeat(25_000),
            "λ".repeat(12_500)
        )
    );
    assert!(result["output_cursor"].as_u64().unwrap() >= 400_005);
    let page = host.invoke(
        &result["process"],
        "read",
        json!({"after_cursor":-1,"max_bytes":32,"max_frames":1}),
    )?;
    assert!(page["next_cursor"]
        .as_u64()
        .is_some_and(|n| n > 0 && n <= 32));
    Ok(())
}

#[test]
fn schema_rejects_untrusted_launch_fields_before_dispatch() -> Result<()> {
    let host = Host::open()?;
    let descriptor = run_command_descriptor();
    assert_eq!(descriptor["qualified_alias"], "tools.run_command");
    assert_eq!(descriptor["params"]["timeout"]["maximum"], 600);
    assert!(descriptor["signature"]
        .as_str()
        .unwrap()
        .starts_with("run_command(command=None, mode='once'"));
    for (key, bad) in [
        ("shell", json!(true)),
        ("process_id", json!("override")),
        ("owner", owner("b", "main")),
        ("mode", json!("terminate")),
        ("argv", json!([42])),
        ("timeout", json!("NaN")),
        ("cols", json!(1)),
        ("restart", json!("forever")),
        ("limit", json!(false)),
        ("profile", Value::Null),
    ] {
        let mut args = fixture("once", "hold")?;
        args[key] = bad;
        assert!(host.run(&args).is_err(), "{key}");
    }
    let mut args = fixture("process", "hold")?;
    args["check"] = true.into();
    assert!(host.run(&args).is_err());
    let cancelled = host
        .commands
        .run_command(&fixture("once", "hold")?, &|| true)
        .unwrap_err();
    assert_eq!(error_code(&cancelled), "cancelled");
    assert_eq!(host.run(&json!({"mode":"processes"}))?, json!([]));
    assert!(!host.project().join("launches").exists());
    Ok(())
}

#[test]
fn remote_input_receipts_wait_and_list_round_trip() -> Result<()> {
    let host = Host::open()?;
    let handle = host.run(&fixture("process", "echo")?)?;
    assert_eq!(handle[KEY]["metadata"]["state"], "running");
    let request = call(&handle, "write", json!({"data":"message\n"}));
    assert!(host.commands.control_admission(&request));
    assert!(!host
        .commands
        .control_admission(&call(&handle, "read", json!({}))));
    let response = host.commands.dispatch(&request, &|| false)?;
    assert!(response[KEY]["metadata"]["input_writes"][0]["write_id"].is_string());
    let waited = host.invoke(&handle, "wait", json!({"timeout":5}))?;
    assert_eq!(waited[KEY]["metadata"]["state"], "exited");
    assert_eq!(
        waited[KEY]["metadata"]["input_writes"][0]["state"],
        "written"
    );
    let stale = host
        .invoke(&handle, "write", json!({"data":"more"}))
        .unwrap_err();
    assert_eq!(error_code(&stale), "stale_execution_handle");
    assert!(!host.commands.control_admission(&request));
    assert_eq!(host.invoke(&handle, "refresh", json!({}))?, waited);
    let page = host.invoke(&handle, "read", json!({"max_bytes":0,"max_frames":0}))?;
    let output = page["frames"]
        .as_array()
        .context("missing frames")?
        .iter()
        .filter_map(|frame| frame["text"].as_str())
        .collect::<String>();
    assert!(output.contains("ECHO:message"));
    let stop = call(&handle, "stop", json!({}));
    assert!(host.commands.control_admission(&stop));
    let stopped = host.commands.dispatch(&stop, &|| false)?;
    assert_eq!(
        stopped[KEY]["metadata"]["stop_receipt"]["outcome"],
        "already_exited"
    );
    assert_eq!(
        host.run(&json!({"mode":"processes","limit":1}))?,
        json!([waited])
    );
    Ok(())
}

#[test]
fn rejects_cross_chat_forgery_stale_controls_and_hidden_methods() -> Result<()> {
    let host = Host::open()?;
    let handle = host.run(&fixture("process", "hold")?)?;
    let stop = call(&handle, "stop", json!({}));
    for (chat, branch) in [("b", "main"), ("a", "foreign")] {
        let other = Commands::new(
            host.service.clone(),
            &host.project(),
            &owner(chat, branch),
            &origin(chat),
            &dispatch(),
        )?;
        assert!(!other.control_admission(&stop));
        assert!(other.dispatch(&stop, &|| false).is_err());
        assert!(other
            .dispatch(&call(&handle, "read", json!({})), &|| false)
            .is_err());
        assert_eq!(
            other.run_command(&json!({"mode":"processes"}), &|| false)?,
            json!([])
        );
    }
    assert!(Commands::new(
        host.service.clone(),
        &host.project(),
        &owner("a", "main"),
        &origin("b"),
        &dispatch()
    )
    .is_err());
    for (key, value) in [
        ("generation", json!(2)),
        ("service", json!("work")),
        ("kind", json!("terminal")),
        ("revision", json!(0)),
        ("revision", json!(999)),
        ("scope", json!({})),
    ] {
        let mut forged = stop.clone();
        forged["handle"][key] = value;
        assert!(!host.commands.control_admission(&forged));
        assert!(host.commands.dispatch(&forged, &|| false).is_err());
    }
    for (method, args) in [
        ("terminate", json!({})),
        ("close", json!({})),
        ("resize", json!({"cols":80,"rows":24})),
        ("signal", json!({"name":"other"})),
        ("write", json!({"data":"danger","expected_revision":2})),
        ("write", json!({"data_base64":"AA=="})),
        ("stop", json!({"force":"false"})),
    ] {
        let forged = call(&handle, method, args);
        assert!(!host.commands.control_admission(&forged));
        assert!(host.commands.dispatch(&forged, &|| false).is_err());
    }
    assert!(host.commands.dispatch(&stop, &|| true).is_err());
    assert_eq!(
        host.invoke(&handle, "inspect", json!({}))?["state"],
        "running"
    );
    let result = host.commands.dispatch(&stop, &|| false)?;
    assert_eq!(result[KEY]["metadata"]["state"], "terminated");
    assert_eq!(
        result[KEY]["metadata"]["stop_receipt"]["outcome"],
        "exit_after_stop_request"
    );
    Ok(())
}

#[test]
fn terminal_controls_return_new_handles_and_preserve_launch_identity() -> Result<()> {
    let host = Host::open()?;
    let mut args = fixture("terminal", "hold")?;
    args["force_pipe_fallback"] = true.into();
    let handle = host.run(&args)?;
    let metadata = &handle[KEY]["metadata"];
    assert_eq!(metadata["true_pty"], false);
    assert_eq!(metadata["transport"], "pipe_fallback");
    assert_eq!(metadata["cols"], 120);
    assert_eq!(metadata["rows"], 30);
    assert_eq!(handle[KEY]["methods"]["items"].as_array().unwrap().len(), 9);
    let resized = host.invoke(&handle, "resize", json!({"cols":90,"rows":50}))?;
    assert_eq!(
        resized[KEY]["metadata"]["resize_receipt"]["supported"],
        false
    );
    assert_eq!(
        resized[KEY]["metadata"]["resize_receipt"]["effective_cols"],
        120
    );
    let detached = host.invoke(&resized, "detach", json!({}))?;
    assert!(
        detached[KEY]["revision"].as_i64().unwrap() > handle[KEY]["revision"].as_i64().unwrap()
    );
    let stale = call(&handle, "resize", json!({"cols":80,"rows":30}));
    assert!(!host.commands.control_admission(&stale));
    assert_eq!(
        error_code(&host.commands.dispatch(&stale, &|| false).unwrap_err()),
        "stale_execution_handle"
    );
    let listed = host.run(&json!({"mode":"terminals"}))?;
    assert_eq!(listed[0][KEY]["id"], handle[KEY]["id"]);
    let closed = host.invoke(&handle, "close", json!({}))?;
    assert_eq!(closed[KEY]["metadata"]["state"], "terminated");
    assert_eq!(host.run(&args)?[KEY]["id"], handle[KEY]["id"]);
    args["rows"] = 45.into();
    assert!(host.run(&args).is_err());
    Ok(())
}

#[test]
fn timeout_and_cancellation_stop_fresh_children_and_surface_distinct_errors() -> Result<()> {
    let host = Host::open()?;
    let mut args = fixture("once", "hold")?;
    args["timeout"] = 0.into();
    let timed_out = host.run(&args).unwrap_err();
    assert_eq!(error_code(&timed_out), "command_timeout");
    assert!(timed_out.to_string().contains("(timed out after 1s)"));
    assert!(timed_out.to_string().contains("process_state: terminated"));
    args["idempotency_key"] = "cancel".into();
    args["timeout"] = 30.into();
    let t = Instant::now();
    let cancelled = host
        .commands
        .run_command(&args, &|| t.elapsed() >= Duration::from_millis(300))
        .unwrap_err();
    assert_eq!(error_code(&cancelled), "cancelled");
    let list = host.run(&json!({"mode":"processes"}))?;
    assert_eq!(list.as_array().unwrap().len(), 2);
    for process in list.as_array().unwrap() {
        assert_eq!(process[KEY]["metadata"]["state"], "terminated");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn terminal_initial_input_reuses_durable_receipt_after_exit() -> Result<()> {
    let host = Host::open()?;
    let args = json!({"mode":"terminal","profile":"sh","command":"echo one >> once; exit","force_pipe_fallback":true,"idempotency_key":"seed"});
    let terminal = host.run(&args)?;
    let receipt = &terminal[KEY]["metadata"]["initial_input"];
    assert!(receipt["write_id"].is_string());
    let waited = host.invoke(&terminal, "wait", json!({"timeout":5.0}))?;
    assert_eq!(waited[KEY]["metadata"]["state"], "exited");
    let replay = host.run(&args)?;
    assert_eq!(
        replay[KEY]["metadata"]["initial_input"]["write_id"],
        receipt["write_id"]
    );
    assert_eq!(fs::read_to_string(host.project().join("once"))?, "one\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn one_shot_leader_exits_and_retains_its_background_child() -> Result<()> {
    let host = Host::open()?;
    let args = json!({"argv":["/bin/sh","-c","sleep 30 &"],"timeout":5});
    let result = host.run(&args)?;
    assert_eq!(result["owned_descendants_running"], true);
    assert_eq!(
        result["process"][KEY]["metadata"]["health"]["leader_alive"],
        false
    );
    let stopped = host.invoke(&result["process"], "stop", json!({}))?;
    assert_eq!(stopped[KEY]["metadata"]["state"], "terminated");
    Ok(())
}

#[test]
#[ignore = "requires the backend CPython environment"]
fn worker_accepts_the_generated_contract_and_round_trips_a_real_handle() -> Result<()> {
    let host = Host::open()?;
    let backend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let handle = host.run(&fixture("process", "hold")?)?;
    let mut terminal_args = fixture("terminal", "hold")?;
    terminal_args["force_pipe_fallback"] = true.into();
    let terminal = host.run(&terminal_args)?;
    let document =
        json!({"descriptor":run_command_descriptor(),"process":handle,"terminal":terminal});
    let script = r#"
import json, sys
sys.path.insert(0,sys.argv[1])
from session_catalog.catalog import _binding
from shell_tool import register, ShellToolDeps
from execution_hosts.capabilities import _PROCESS_METHODS, _TERMINAL_METHODS
from kernel_runtime.worker_bridge import _parse_remote_handle
from kernel_runtime.proxy_arguments import declared_parameter_order
document=json.load(sys.stdin)
class Registry:
    def register(self,tool):
        actual = document['descriptor']
        expected = _binding(tool)
        for key, value in expected.items():
            if key != 'handler_revision':
                assert actual[key] == value, (key,actual[key],value)
        assert declared_parameter_order(actual['params'],actual['signature']) == list(tool.params)
class Bridge:
    def invoke(self, descriptor, args):
        assert descriptor['ref_id'] == 'cap_test'
        return args
bridge=Bridge()
register(Registry(),ShellToolDeps(None,None))
for key, methods in [('process',_PROCESS_METHODS),('terminal',_TERMINAL_METHODS)]:
    assert document[key]['$variant1_handle']['methods']['items'] == methods
    handle=_parse_remote_handle(document[key], bridge)
    assert handle.service=='execution' and handle.kind==key and handle.metadata['state']=='running'
    if key=='process':
        print(json.dumps(handle.stop(force=True)))
"#;
    let mut child = Command::new(python)
        .args(["-B", "-I", "-c", script])
        .arg(backend)
        .current_dir(host.project())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    serde_json::to_writer(child.stdin.take().unwrap(), &document)?;
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args: Value = serde_json::from_slice(&output.stdout)?;
    assert!(host.commands.control_admission(&args));
    let stopped = host.commands.dispatch(&args, &|| false)?;
    assert_eq!(stopped[KEY]["metadata"]["state"], "terminated");
    Ok(())
}

#[test]
fn host_project_environment_is_overridable_and_cannot_be_injected_as_tool_authority() -> Result<()>
{
    let host = Host::open()?;
    let profile = json!({"profile_id":"env-1","variables":{"COUNT":"project","TERM":"project-term","PROJECT_ONLY":"ok"},"shell":{"profile":"project-shell"}});
    let commands = Commands::new(
        host.service.clone(),
        &host.project(),
        &owner("a", "main"),
        &origin("a"),
        &dispatch(),
    )?
    .with_project_environment(&profile)?;
    let mut args = fixture("once", "fail")?;
    let first = commands.run_command(&args, &|| false)?;
    assert!(first["stdout"]
        .as_str()
        .unwrap()
        .contains("out:project-term:11"));
    let inspected = host.invoke(&first["process"], "inspect", json!({}))?;
    assert_eq!(inspected["recipe"]["environment"]["PROJECT_ONLY"], "ok");
    assert_eq!(inspected["recipe"]["environment_profile_id"], "env-1");
    args["idempotency_key"] = "second".into();
    args["environment_profile_id"] = "explicit".into();
    args["environment"]["TERM"] = "override".into();
    let second = commands.run_command(&args, &|| false)?;
    assert!(second["stdout"]
        .as_str()
        .unwrap()
        .contains("out:override:11"));
    assert_eq!(
        host.invoke(&second["process"], "inspect", json!({}))?["recipe"]["environment_profile_id"],
        "explicit"
    );
    args["project_environment"] = json!({"variables":{"KEY":"bad"}});
    assert!(commands.run_command(&args, &|| false).is_err());
    let mut terminal = fixture("terminal", "hold")?;
    terminal["force_pipe_fallback"] = true.into();
    let handle = commands.run_command(&terminal, &|| false)?;
    assert_eq!(handle[KEY]["metadata"]["profile"], "project-shell");
    host.invoke(&handle, "close", json!({}))?;
    Ok(())
}

#[test]
fn removed_project_fences_new_relative_launches_but_keeps_owned_handles_controllable() -> Result<()>
{
    let host = Host::open()?;
    let handle = host.run(&fixture("process", "hold")?)?;
    let gone = Commands::new(
        host.service.clone(),
        &host.project().join("unavailable"),
        &owner("a", "main"),
        &origin("a"),
        &dispatch(),
    )?;
    assert!(gone
        .run_command(&fixture("process", "hold")?, &|| false)
        .is_err());
    let request = call(&handle, "stop", json!({}));
    assert!(gone.control_admission(&request));
    assert_eq!(
        gone.dispatch(&request, &|| false)?[KEY]["metadata"]["state"],
        "terminated"
    );
    assert_eq!(
        gone.run_command(&json!({"mode":"processes"}), &|| false)?[0][KEY]["id"],
        handle[KEY]["id"]
    );
    let mut explicit = fixture("once", "fail")?;
    explicit["idempotency_key"] = "absolute".into();
    explicit["cwd"] = json!(host.project());
    assert_eq!(
        gone.run_command(&explicit, &|| false)?["cwd_within_project"],
        false
    );
    Ok(())
}
