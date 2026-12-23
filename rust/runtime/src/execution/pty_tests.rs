use super::*;
use crate::artifacts::ArtifactStore;
use std::cell::Cell;
use std::fs;
use std::io::{self, Write};
use tempfile::TempDir;

const CHILD: &str = "execution::pty_tests::pipe_child_fixture";

#[test]
#[ignore = "private subprocess for terminal transport tests"]
fn pipe_child_fixture() {
    if std::env::var("VARIANT1_PTY_FIXTURE").as_deref() != Ok("active") {
        return;
    }
    let mut attempts = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("attempts")
        .unwrap();
    writeln!(attempts, "started").unwrap();
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    println!("received {}", line.trim());
    eprintln!("stderr merged");
}

struct Fixture {
    service: ExecutionService,
    root: TempDir,
}

impl Fixture {
    fn open() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let artifacts = Arc::new(ArtifactStore::open(root.path().join("artifacts"))?);
        let store = ExecutionStore::open(root.path().join("execution.sqlite3"), artifacts, 4096)?;
        Ok(Self {
            service: ExecutionService::new(Arc::new(store), "host")?,
            root,
        })
    }

    fn plan(&self) -> Result<Plan> {
        let mut plan = Plan::terminal(
            &json!({"kind":"chat","id":"chat","scope":{"chat_id":"chat","branch_id":"branch"}}),
            &json!({
                "terminal_id":"test","cwd":self.root.path(),"initial_input":"hello 東京\n",
                "argv":[std::env::current_exe()?, "--ignored", "--nocapture", "--exact", CHILD],
                "environment":{"VARIANT1_PTY_FIXTURE":"active"}
            }),
        )?;
        plan.spec.transport = Transport::Pty;
        Ok(plan)
    }
}

#[test]
fn allocation_failure_uses_one_disclosed_pipe_and_replays_only_the_receipt() -> Result<()> {
    let fixture = Fixture::open()?;
    let service = &fixture.service;
    let (record, admitted) = service.launch_with_pty(fixture.plan()?, &|| false, |spec| {
        assert_eq!(spec.transport, Transport::Pty);
        Ok(None)
    })?;
    assert!(admitted);
    assert_eq!(record["transport"], "pipe_fallback");
    let caps = &record["capabilities"];
    for key in ["true_pty", "ansi", "resize", "cursor_motion"] {
        assert_eq!(caps[key], false);
    }
    assert_eq!(caps["foreground_interrupt"], cfg!(unix));
    assert_eq!(caps["unicode"], true);
    assert!(caps["degraded_reason"]
        .as_str()
        .unwrap()
        .contains("before launch"));
    let done = service.action_for_chat(
        "terminal",
        "test",
        "chat",
        "wait",
        &json!({"timeout":10}),
        || false,
    )?;
    assert_eq!(done["state"], "exited");
    assert_eq!(done["exit_code"], 0);
    let (again, fresh) = service.launch_with_pty(fixture.plan()?, &|| false, |_| {
        panic!("terminal admission was replayed")
    })?;
    assert!(!fresh);
    assert_eq!(again["capabilities"], *caps);
    assert_eq!(
        again["initial_input"]["write_id"],
        record["initial_input"]["write_id"]
    );
    assert_eq!(again["initial_input"]["state"], "written");
    let page = service.action_for_chat("terminal", "test", "chat", "read", &json!({}), || false)?;
    let output: String = page["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(output.matches("received hello 東京").count(), 1);
    assert_eq!(output.matches("stderr merged").count(), 1);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("attempts"))?,
        "started\n"
    );
    service.shutdown()
}

#[test]
fn permission_or_ambiguous_launch_errors_never_downgrade() -> Result<()> {
    for kind in [
        ErrorKind::PermissionDenied,
        ErrorKind::NotFound,
        ErrorKind::Other,
    ] {
        let fixture = Fixture::open()?;
        let service = &fixture.service;
        let result = service.launch_with_pty(fixture.plan()?, &|| false, |_| Err(kind.into()));
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            kind
        );
        let (again, fresh) = service.launch_with_pty(fixture.plan()?, &|| false, |_| {
            panic!("failed launch was retried")
        })?;
        assert!(!fresh);
        assert_eq!(again["state"], "failed");
        assert!(again["pid"].is_null());
        assert!(!fixture.root.path().join("attempts").exists());
    }
    Ok(())
}

#[test]
fn revoked_or_changed_reservations_cannot_start_a_fallback() -> Result<()> {
    for event in ["cancel", "shutdown", "retire", "stop", "ownership"] {
        let fixture = Fixture::open()?;
        let service = &fixture.service;
        let cancel = Cell::new(false);
        let result = service.launch_with_pty(fixture.plan()?, &|| cancel.get(), |_| {
            match event {
                "cancel" => cancel.set(true),
                "shutdown" => lock(&service.registry).closing = true,
                "retire" => service.store().retire_chat("chat").unwrap(),
                "stop" => service.job(&Key::new("terminal", "test").unwrap()).unwrap()
                    .request_stop(true, &|| false).unwrap(),
                "ownership" => {
                    let db = rusqlite::Connection::open(fixture.root.path().join("execution.sqlite3")).unwrap();
                    assert_eq!(db.execute(
                        "UPDATE execution_terminal SET backend_instance_id='other' WHERE terminal_id='test'",
                        [],
                    ).unwrap(), 1);
                }
                _ => unreachable!(),
            }
            Ok(None)
        });
        assert!(result.is_err(), "{event}");
        let record = service.store().get("terminal", "test", None)?;
        assert!(record["pid"].is_null(), "{event}");
        if event == "ownership" {
            assert_eq!(record["backend_instance_id"], "other");
            assert_eq!(record["revision"], 1);
            assert_eq!(record["state"], "starting");
        } else {
            assert_eq!(record["state"], "terminated", "{event}");
        }
        assert!(!fixture.root.path().join("attempts").exists(), "{event}");
        assert!(lock(&service.registry).jobs.is_empty());
    }
    Ok(())
}
