use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use variant1_runtime::{
    broker::{ToolRegistry, ToolRuntime},
    kernel::{CellRequest, KernelConfig, KernelManager},
    mutation_worker::MutationWorkerClient,
};

const CHAT: &str = "alpha";

struct Fixture {
    manager: KernelManager,
    tools: ToolRuntime,
    root: tempfile::TempDir,
    cwd: PathBuf,
}

impl Fixture {
    fn new() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let python = app.join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        });
        if !python.is_file() {
            eprintln!("Skipping mutation bridge tests without the checkout CPython environment");
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("project Δ");
        fs::create_dir(&cwd)?;
        let mut config = KernelConfig::source(app, root.path(), "mutation-broker")?;
        config.fanout = 1;
        let manager = KernelManager::open(config)?;
        let mut registry = ToolRegistry::default();
        registry.mutation_worker(MutationWorkerClient::source(
            app,
            &root.path().join("workers"),
        )?);
        let tools = ToolRuntime::with_registry(root.path(), "mutation-broker", &manager, registry)?;
        tools.select(CHAT, "build")?;
        Ok(Some(Self {
            manager,
            tools,
            root,
            cwd,
        }))
    }

    fn set_authority(&self, enabled: bool, expected_revision: u64) -> Result<()> {
        self.tools.set_mutation(
            CHAT,
            enabled,
            expected_revision,
            &json!({"kind":"user","id":"test"}),
        )?;
        let state = self.tools.mutation_status(CHAT, 10)?;
        assert_eq!(state["authority"]["effective_write_enabled"], enabled);
        assert_eq!(
            state["authority"]["authority_revision"],
            expected_revision + 1
        );
        Ok(())
    }

    fn history(&self) -> Result<Value> {
        self.tools.mutation_history(CHAT, 100)
    }

    async fn cell(&self, chat: &str, id: &str, code: &str) -> Result<()> {
        let mut request = CellRequest {
            chat_id: chat.into(),
            run_id: "run".into(),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            generation: self.manager.generation(chat)?,
            cwd: self.cwd.clone(),
            namespace: json!({}),
            code: code.into(),
            timeout: Some(Duration::from_secs(25)),
        };
        let handler = self.tools.prepare(&mut request, "build")?;
        let (_keep, cancel) = watch::channel(false);
        let (progress, _events) = mpsc::channel(64);
        let response = timeout(
            Duration::from_secs(35),
            self.manager.execute(request, handler, cancel, progress),
        )
        .await??;
        ensure!(
            response.status == "ok",
            "cell {id} failed; mutation reports: {}; cell result: {}",
            self.tools.mutation_status(chat, 10)?["failures"],
            response.to_dict()
        );
        Ok(())
    }

    async fn close(self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

#[tokio::test]
async fn tested_synthesis_uses_real_scoped_proxies_and_survives_worker_restart() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    fs::write(f.cwd.join("demo.txt"), "real\n")?;
    f.set_authority(true, 0)?;
    f.cell(
        CHAT,
        "synthesize",
        r#"
def lookup(path, suffix='!'):
    return tools.read_file(path).strip() + suffix

report = toolbelt.synthesize(
    lookup, slot=7,
    tests=[{'arguments': {'path': 'demo.txt'}, 'mocks': {'read_file': 'mock'}, 'expected': 'mock!'}],
    invoke={'path': 'demo.txt'},
)
assert report['installed'] and report['slot_version'] == 1, report
assert report['examples']['passed'] == 1, report
assert report['result'] == 'real!', report
assert report['first_call']['status'] == 'ok', report
assert report['first_call']['receipt_id'], report
assert tools.lookup('demo.txt', '?') == 'real?'
"#,
    )
    .await?;
    let status = f.tools.mutation_status(CHAT, 10)?;
    assert_eq!(status["active"][0]["version"], 1);
    assert_eq!(status["probation"][0]["status"], "passed");
    assert_eq!(status["probation"][0]["successful_calls"], 2);
    let generation = f.manager.generation(CHAT)?;
    let db = Connection::open_with_flags(
        f.root.path().join("data/astb/kernel-tool-receipts.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let admitted: u64 = db.query_row(
        "SELECT COUNT(*) FROM kernel_tool_admission WHERE capability='read_file'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(admitted, 2);
    let history = f.history()?;
    let invocations = history["invocations"].as_array().unwrap();
    assert_eq!(invocations.len(), 2, "{history}");
    for item in invocations {
        assert_eq!(item["kernel_generation"], generation);
        assert_eq!(item["status"], "succeeded");
        assert_eq!(item["metadata"]["cell_execution_id"], "synthesize");
        let calls = item["observed_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1, "{item}");
        assert_eq!(calls[0]["proxy"], "tools.read_file");
        assert_eq!(calls[0]["ok"], true);
        let settled: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM kernel_tool_admission JOIN kernel_tool_outcome USING(id)
                WHERE id=? AND chat_id=? AND capability='read_file' AND status='ok')",
            params![calls[0]["receipt_id"].as_str(), CHAT],
            |row| row.get(0),
        )?;
        assert!(settled, "{item}");
    }
    drop(db);
    f.cell(
        "beta",
        "unrelated",
        r#"
assert "lookup" not in tools.aliases()
"#,
    )
    .await?;
    assert_eq!(f.tools.mutation_status("beta", 10)?["active"], json!([]));
    f.manager.retire(CHAT, generation).await?;
    fs::write(f.cwd.join("demo.txt"), "different")?;
    f.cell(
        CHAT,
        "restored",
        r#"
assert tools.lookup(path='demo.txt') == 'different!'
"#,
    )
    .await?;
    assert!(f.manager.generation(CHAT)? > generation);
    f.close().await
}

#[tokio::test]
async fn authoring_is_opt_in_and_saved_targets_cannot_overwrite_new_revisions() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    assert_eq!(
        f.tools.mutation_status(CHAT, 10)?["authority"]["effective_write_enabled"],
        false
    );
    f.cell(
        CHAT,
        "disabled",
        r#"
def price(amount):
    return amount + 1
try:
    toolbelt.synthesize(price, slot=7)
except RuntimeError:
    pass
else:
    raise AssertionError('authoring allowed before explicit enablement')
assert 'price' not in tools.aliases()
"#,
    )
    .await?;
    assert_eq!(f.tools.mutation_status(CHAT, 10)?["drafts"], json!([]));
    f.set_authority(true, 0)?;
    assert!(f.set_authority(false, 0).is_err());
    f.cell(
        CHAT,
        "revisions",
        r#"
def revised(amount):
    return amount * 3

assert toolbelt.synthesize(price, slot=7)['installed']
original = tools.price
assert original(3) == 4
assert toolbelt.mount('operate')['installed']
assert 'price' not in tools.aliases()
assert original(4) == 5
assert toolbelt.mount('build')['installed']
assert tools.price(5) == 6
report = toolbelt.mutate(original, using=revised)
assert report['installed'] and report['slot_version'] == 2, report
assert tools.price(3) == 9
try:
    original(5)
except RuntimeError:
    pass
else:
    raise AssertionError('replaced proxy was still callable')
try:
    toolbelt.mutate(original, using=price)
except Variant1CapabilityError as exc:
    assert 'stale_mutation_target' in str(exc), exc
else:
    raise AssertionError('saved target overwrote a newer version')
assert tools.price(3) == 9
assert toolbelt.rollback(slot='build/7')['slot_version'] == 1
assert tools.price(3) == 4
"#,
    )
    .await?;
    assert_eq!(
        f.tools.mutation_status(CHAT, 10)?["active"][0]["version"],
        1
    );
    assert_eq!(f.history()?["invocations"].as_array().unwrap().len(), 6);
    f.set_authority(false, 1)?;
    f.cell(
        CHAT,
        "revoked",
        r#"
assert tools.price(6) == 7
assert original(7) == 8
try:
    toolbelt.mutate(tools.price, using=revised)
except RuntimeError:
    pass
else:
    raise AssertionError('revoked authoring permission was reused')
"#,
    )
    .await?;
    assert_eq!(f.history()?["versions"].as_array().unwrap().len(), 2);
    assert_eq!(f.history()?["invocations"].as_array().unwrap().len(), 8);
    f.set_authority(true, 2)?;
    f.cell(
        CHAT,
        "reset",
        r#"
toolbelt.reset(slot='build/7')
assert 'price' not in tools.aliases()
"#,
    )
    .await?;
    assert_eq!(f.tools.mutation_status(CHAT, 10)?["active"], json!([]));
    f.close().await
}

#[tokio::test]
async fn method_replacement_preserves_siblings_and_nested_blob_dispatch_grants() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    let store = f.manager.artifacts()?;
    let granted = store.put_bytes(b"payload", "text/plain", "test", CHAT)?;
    let foreign = store.put_bytes(b"restricted", "text/plain", "test", "beta")?;
    f.cell(
        CHAT,
        "method",
        &format!(
            r#"
granted = "{granted}"
foreign = "{foreign}"
def load(ref):
    return artifacts.blob(ref=ref).read_bytes().decode("utf-8")

def patched(ref):
    return 'patched:' + ref

report = toolbelt.synthesize(load, slot=7, invoke={{'ref': granted}})
assert report['result'] == 'payload', report
try:
    tools.load(foreign)
except Variant1CapabilityError:
    pass
else:
    raise AssertionError('candidate read another chat artifact')
change = toolbelt.mutate(artifacts.read_text, using=patched)
assert change['installed'] and change['slot_version'] == 1, change
assert artifacts.read_text(ref=granted) == 'patched:' + granted
assert artifacts.blob(ref=granted).read_bytes() == b'payload'
"#
        ),
    )
    .await?;
    f.cell(
        CHAT,
        "method-again",
        r#"
assert artifacts.read_text(ref=granted) == 'patched:' + granted
assert artifacts.blob(ref=granted).read_bytes() == b'payload'
assert tools.load(granted) == 'payload'
"#,
    )
    .await?;
    let history = f.history()?;
    let calls = history["invocations"].as_array().unwrap();
    assert_eq!(calls.len(), 5, "{history}");
    for item in calls.iter().filter(|item| {
        item["status"] == "succeeded" && item["slot_id"].as_str().unwrap().ends_with("/build/7")
    }) {
        let observed = item["observed_calls"].as_array().unwrap();
        assert_eq!(observed.len(), 2, "{item}");
        assert_eq!(observed[0]["proxy"], "artifacts.blob");
        assert_eq!(
            observed[1]["proxy"],
            "__variant1_internal.remote_handle_dispatch"
        );
    }
    assert_eq!(
        calls
            .iter()
            .filter(|item| item["status"] == "failed")
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|item| item["metadata"]["method"] == "read_text")
            .count(),
        2
    );
    f.close().await
}

#[tokio::test]
async fn failed_first_call_preserves_activation_receipt_and_repairs_exact_target_once() -> Result<()>
{
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    f.cell(
        CHAT,
        "repair",
        r#"
def fee(arguments):
    raise ValueError('invalid amount')

def corrected(arguments):
    return arguments['amount'] + 1

args = {'arguments': {'amount': 17}}
try:
    toolbelt.synthesize(fee, slot=8, invoke=args)
except Variant1CapabilityError as exc:
    report = exc.receipt['result_metadata']['mutation_activation']
    assert exc.failure.target == 'tools.fee', exc.failure
else:
    raise AssertionError('failed first call was reported as success')
failure = toolbelt.last_failure()
assert failure.target == 'tools.fee' and failure.arguments == args, failure
assert failure.receipt['receipt_id'] == report['first_call']['receipt_id']
fixed = toolbelt.mutate(failure, using=corrected, invoke=failure.arguments)
assert fixed['slot_version'] == 2 and fixed['result'] == 18, fixed

def refuses(arguments):
    return {'ok': False, 'error': 'invoice is locked'}

other = toolbelt.mutate(tools.fee, using=refuses, invoke=args)
assert other['slot_version'] == 3 and other['first_call']['status'] == 'unsuccessful', other
failure = toolbelt.last_failure()
assert failure.target == 'tools.fee' and failure.arguments == args, failure
assert failure.receipt['receipt_id'] == other['first_call']['receipt_id']
assert failure.receipt['receipt_id'] != report['first_call']['receipt_id']
assert toolbelt.mutate(failure, using=corrected, invoke=failure.arguments)['slot_version'] == 4
"#,
    )
    .await?;
    let history = f.history()?;
    let calls = history["invocations"].as_array().unwrap();
    assert_eq!(calls.len(), 4, "{history}");
    for (version, status) in [
        (1, "failed"),
        (2, "succeeded"),
        (3, "succeeded"),
        (4, "succeeded"),
    ] {
        let item = calls
            .iter()
            .find(|call| call["version"] == version)
            .unwrap();
        assert_eq!(item["status"], status);
        assert!(item["slot_id"].as_str().unwrap().ends_with("/build/8"));
    }
    f.close().await
}

#[tokio::test]
async fn a_caught_post_launch_error_cannot_confirm_a_nested_mutation() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    f.cell(
        CHAT,
        "nested-command",
        r#"
import sys
def launch_once(program):
    try:
        tools.run_command(
            argv=[program, "-I", "-S", "-c", "with open('effect','ab') as f: f.write(b'x')\nraise SystemExit(7)"],
            check=True, idempotency_key="nested",
        )
    except RuntimeError:
        return "caught"

try:
    toolbelt.synthesize(launch_once, slot=7, invoke={"program":sys.executable})
except Variant1CapabilityError as exc:
    assert exc.code == "unknown_effect" and exc.receipt["status"] == "unknown_effect", exc.receipt
    first = exc.receipt["result_metadata"]["mutation_activation"]["first_call"]
    assert first["status"] == "unknown_effect" and first["error"]["may_have_applied"], first
else:
    raise AssertionError("The candidate hid a possible effect")
try:
    tools.launch_once(sys.executable)
except Variant1CapabilityError as exc:
    assert exc.code == "unknown_effect" and exc.receipt["status"] == "unknown_effect", exc.receipt
else:
    raise AssertionError("Keyed replay lost uncertainty")
"#,
    )
    .await?;
    assert_eq!(fs::read(f.cwd.join("effect"))?, b"x");
    let db = Connection::open_with_flags(
        f.root.path().join("data/astb/kernel-tool-receipts.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let attempts: u64 = db.query_row(
        "SELECT COUNT(*) FROM kernel_tool_admission a JOIN kernel_tool_outcome o USING(id)
         WHERE a.capability='run_command' AND o.status='unknown_effect' AND o.code='tool_error'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(attempts, 2);
    drop(db);
    f.close().await
}

#[tokio::test]
async fn failed_candidate_after_successful_command_preserves_effect_without_replay() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    f.cell(
        CHAT,
        "partial-effect",
        r#"
import sys
def append_then_read(program, path, fail):
    tools.run_command(argv=[program, "-I", "-S", "-c",
        "import sys\nwith open(sys.argv[1],'ab') as stream: stream.write(b'x')", path], check=True)
    data = tools.read_file(path)
    if fail:
        raise ValueError("postprocessing failed")
    return data

args = {"program":sys.executable, "path":"effect", "fail":True}
try:
    toolbelt.synthesize(append_then_read, slot=7, invoke=args)
except Variant1CapabilityError as exc:
    assert exc.code == "candidate_execution_error", exc
    assert "postprocessing failed" in str(exc) and "before retrying" in str(exc), exc
    first = exc.receipt["result_metadata"]["mutation_activation"]["first_call"]
    assert first["error"]["may_have_applied"] and not first["error"]["retryable"], first
    failure = toolbelt.last_failure()
    assert failure.arguments == args and failure.receipt["receipt_id"] == first["receipt_id"]
    for receipt in (exc.receipt, first["receipt"], failure.receipt):
        assert receipt["status"] == "unknown_effect", receipt
        assert receipt["error"] == {"code":exc.code, "may_have_applied":True, "retryable":False}, receipt
else:
    raise AssertionError("A post-effect exception was lost")
assert tools.append_then_read(sys.executable, "second", False) == "x"
"#,
    )
    .await?;
    assert_eq!(fs::read(f.cwd.join("effect"))?, b"x");
    assert_eq!(fs::read(f.cwd.join("second"))?, b"x");
    let db = Connection::open_with_flags(
        f.root.path().join("data/astb/kernel-tool-receipts.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let counts: (u64, u64, u64) = db.query_row(
        "SELECT count(*) FILTER (WHERE a.capability='run_command'),
                count(*) FILTER (WHERE a.capability='run_command' AND o.status='ok'),
                count(*) FILTER (WHERE o.status='unknown_effect' AND o.code='candidate_execution_error')
         FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(counts, (2, 2, 2));
    drop(db);
    f.close().await
}

#[tokio::test]
async fn failed_candidate_after_read_or_rejected_command_does_not_claim_a_write() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    fs::write(f.cwd.join("fixture.txt"), "unchanged")?;
    f.cell(
        CHAT,
        "no-effect",
        r#"
def inspect_and_fail(operation):
    if operation == "reject":
        tools.run_command(argv=[])
    elif operation == "list":
        tools.run_command(mode="processes")
    else:
        tools.read_file("fixture.txt")
    raise ValueError("read completed")

assert toolbelt.synthesize(inspect_and_fail, slot=7)["installed"]
for operation in ("read", "list", "reject"):
    try:
        tools.inspect_and_fail(operation)
    except Variant1CapabilityError as exc:
        assert exc.code == "candidate_execution_error", exc
        assert exc.receipt["status"] == "failed" and "error" not in exc.receipt, exc.receipt
        assert ("read completed" in str(exc)) == (operation != "reject"), exc
    else:
        raise AssertionError(operation)
"#,
    )
    .await?;
    f.close().await
}

#[tokio::test]
async fn nested_overlay_uses_current_seed_wrapper_and_detects_proxy_cycles() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.set_authority(true, 0)?;
    fs::write(f.cwd.join("data.txt"), "abc")?;
    f.cell(
        CHAT,
        "chain",
        r#"
def uppercase(path):
    return tools.read_file(path).upper()

def tag(path):
    return '[' + tools.read_file(path) + ']'

def loop(path):
    return tools.tag(path)

assert toolbelt.mutate(tools.read_file, using=uppercase)['installed']
assert tools.read_file(path='data.txt') == 'ABC'
report = toolbelt.synthesize(tag, invoke={'path': 'data.txt'})
assert report['installed'] and report['result'] == '[ABC]', report
assert toolbelt.mutate(tools.read_file, using=loop)['installed']
try:
    tools.tag('data.txt')
except Variant1CapabilityError as exc:
    assert 'cyclic mutation dependency' in str(exc), exc
else:
    raise AssertionError('recursive proxy loop succeeded')
assert toolbelt.rollback(slot='build/1')['slot_version'] == 1
assert tools.tag('data.txt') == '[ABC]'
"#,
    )
    .await?;
    let history = f.history()?;
    let calls = history["invocations"].as_array().unwrap();
    assert_eq!(calls.len(), 7, "{history}");
    assert_eq!(
        calls
            .iter()
            .filter(|item| item["status"] == "failed")
            .count(),
        2
    );
    f.close().await
}
