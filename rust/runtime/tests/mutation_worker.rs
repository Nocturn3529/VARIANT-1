use anyhow::{ensure, Result};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};
use variant1_runtime::{
    bridge::Cancellation,
    identity,
    mutation_worker::{
        error_code, traceback, MutationWorkerClient, ProxyHandler, WorkerLimits, WORKER_PROTOCOL,
    },
};

struct Fixture {
    root: tempfile::TempDir,
    python: PathBuf,
    worker: MutationWorkerClient,
}

impl Fixture {
    fn open() -> Result<Option<Self>> {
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
            eprintln!("Skipping mutation worker tests without the checkout Python environment");
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let worker = MutationWorkerClient::source(app, &root.path().join("workers"))?;
        Ok(Some(Self {
            root,
            python,
            worker,
        }))
    }

    fn empty(&self) -> Result<()> {
        ensure!(
            fs::read_dir(self.root.path().join("workers"))?
                .next()
                .is_none(),
            "mutation workspace not retired"
        );
        Ok(())
    }

    fn script(&self, source: &str) -> Result<MutationWorkerClient> {
        MutationWorkerClient::new(
            &self.root.path().join("workers"),
            vec![
                self.python.to_str().unwrap().to_owned(),
                "-I".into(),
                "-u".into(),
                "-c".into(),
                format!("import json,sys\nreq=json.loads(input())\n{source}"),
            ],
        )
    }
}

fn unused() -> ProxyHandler {
    Arc::new(|_, _| panic!("unexpected proxy call"))
}

#[tokio::test]
async fn validation_never_executes_and_contract_and_execution_failures_are_distinct() -> Result<()>
{
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let token = Cancellation::default();
    let source = "raise RuntimeError('side effect')\ndef run(arguments): return 5";
    let report = f
        .worker
        .run(json!({"mode":"validate","source":source}), unused(), &token)
        .await?;
    assert_eq!(report["schema"], WORKER_PROTOCOL);
    assert_eq!(report["language_policy"], "full-python.same-user.v1");
    assert_eq!(report["process_access"], "user");
    assert_eq!(report["execution_mode"], "same_user");
    assert_eq!(report["worker_boundary"], "separate-process-job.v1");
    assert_eq!(report["source_sha256"].as_str().unwrap().len(), 64);
    let failure = f
        .worker
        .run(json!({"mode":"execute","source":source}), unused(), &token)
        .await
        .unwrap_err();
    assert_eq!(error_code(&failure), "candidate_execution_error");
    assert!(traceback(&failure).contains("RuntimeError: side effect"));
    let invalid = f
        .worker
        .run(
            json!({"mode":"validate","source":"async def run(arguments): pass"}),
            unused(),
            &token,
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&invalid), "candidate_contract_error");
    f.empty()
}

#[tokio::test]
async fn real_mutations_run_once_with_workspace_binding_and_tree_retirement() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let report=f.worker.run(json!({
        "mode":"execute","source":r#"
import os,sys,subprocess,pathlib
def run(arguments):
    gate=pathlib.Path(os.environ["VARIANT1_KERNEL_GATE_FILE"])
    assert not any(k.upper().startswith("VARIANT1_RUST_") or k.upper() == "VARIANT1_SECRETSTORE_KEY" for k in os.environ)
    assert gate.read_text() == os.environ["VARIANT1_KERNEL_GATE_TOKEN"]
    assert os.environ["TEMP"]==str(gate.parent)
    with open("record","a",encoding="utf-8") as stream:
        stream.write(arguments["text"])
    print("stdout")
    print("stderr",file=sys.stderr)
    child=subprocess.Popen([sys.executable,"-I","-c","import time;time.sleep(45)"])
    return {"coords":[4,arguments["host"]],"children":{"PROCESS_IDS":[{"pid":child.pid},os.getpid()]}}
"#,
        "workspace_roots":[f.root.path()],"arguments":{"text":"one","host":std::process::id()}
    }),unused(),&Cancellation::default()).await?;
    assert_eq!(fs::read_to_string(f.root.path().join("record"))?, "one");
    let output = report["stdout"].as_str().unwrap();
    assert!(output.contains("stdout") && output.contains("stderr"));
    let child = report["result"]["children"]["PROCESS_IDS"][0]["pid"]
        .as_u64()
        .unwrap() as u32;
    assert!(identity::birth(child).is_err());
    f.empty()
}

#[tokio::test]
async fn typed_proxy_arguments_and_hidden_handle_return_through_the_same_scope() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let observed = Arc::new(Mutex::new(Vec::new()));
    let captured = observed.clone();
    let dispatcher = "__variant1_internal.remote_handle_dispatch";
    let identity =
        json!({"service":"connectors","kind":"mcp","id":"lease","generation":1,"revision":3});
    let expected = identity.clone();
    let proxy: ProxyHandler = Arc::new(move |call, cancel| {
        assert!(!cancel.is_cancelled());
        assert!(call.request_id.starts_with("mcall_"));
        captured.lock().unwrap().push(call.request_id.clone());
        let reply = match call.proxy.as_str() {
            "connectors.search" => {
                assert_eq!(call.arguments, json!({"query":"entry","kind":"tool"}));
                let mut handle = expected.clone();
                handle["metadata"] =
                    json!({"name":"lookup","server_id":"fixture","schema_included":true});
                handle["_dispatch"] = json!({"schema":"variant1.remote-handle-dispatch.v1","ref_id":"fixture","handler_revision":"variant1.remote-handle-dispatch-handler.v1"});
                handle["methods"] = json!({"schema":"variant1.remote-handle-methods.v1","items":[{"name":"invoke","returns":"dict","params":[{"name":"arguments","type":"object"}]}]});
                json!({"ok":true,"result":{"mcp":[{"$variant1_handle":handle}],"plugins":[]},"receipt_id":"receipt-search"})
            }
            name if name == dispatcher => {
                assert_eq!(call.arguments["handle"], expected);
                assert_eq!(call.arguments["method"], "invoke");
                assert_eq!(call.arguments["arguments"]["arguments"], json!({"id":27}));
                json!({"ok":true,"request_id":"not-authoritative","result":{"value":42},"receipt_id":"receipt-result"})
            }
            _ => panic!("unexpected proxy"),
        };
        Box::pin(async move { Ok(reply) })
    });
    let report=f.worker.run(json!({
        "mode":"execute","arguments":{"id":27},
        "source":r#"
def run(arguments):
    found=connectors.search("entry",kind="tool")
    handle=found["mcp"][0]
    result=handle.invoke(arguments=arguments)
    return {"handle":handle,"value":result["value"],"private":"__variant1_internal" in globals()}
"#,
        "proxy_contracts":{
            "connectors.search":{"parameters":["query","kind"]},
            (dispatcher):{"parameters":["handle","method","arguments"],"internal_role":"remote_handle_dispatch"}
        }
    }),proxy,&Cancellation::default()).await?;
    assert_eq!(
        report["result"],
        json!({"value":42,"handle":identity,"private":false})
    );
    assert_eq!(report["observed_calls"][0]["receipt_id"], "receipt-search");
    assert_eq!(report["observed_calls"][1]["receipt_id"], "receipt-result");
    let calls = observed.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0], calls[1]);
    f.empty()
}

#[tokio::test]
async fn cancellation_before_launch_and_during_proxy_and_timeout_always_retire() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let token = Cancellation::default();
    token.cancel();
    let request = json!({"mode":"execute","source":"def run(arguments): return tools.pause()","proxy_contracts":{"tools.pause":{"parameters":[]}}});
    let failure = f
        .worker
        .run(request.clone(), unused(), &token)
        .await
        .unwrap_err();
    assert_eq!(error_code(&failure), "cancelled");
    f.empty()?;
    let started = Arc::new(Notify::new());
    let notified = started.clone();
    let child = Arc::new(Mutex::new(None));
    let observed = child.clone();
    let proxy: ProxyHandler = Arc::new(move |_, cancel| {
        *observed.lock().unwrap() = Some(cancel);
        notified.notify_one();
        Box::pin(std::future::pending())
    });
    let token = Cancellation::default();
    let (result, _) = timeout(Duration::from_secs(10), async {
        tokio::join!(f.worker.run(request, proxy, &token), async {
            started.notified().await;
            token.cancel();
        })
    })
    .await?;
    assert_eq!(error_code(&result.unwrap_err()), "cancelled");
    assert!(child.lock().unwrap().as_ref().unwrap().is_cancelled());
    f.empty()?;
    let limited = f.worker.clone().with_limits(WorkerLimits {
        timeout: Duration::from_millis(250),
        ..Default::default()
    })?;
    let timeout_error = limited
        .run(
            json!({"source":"import time\ndef run(arguments): time.sleep(40)"}),
            unused(),
            &Cancellation::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&timeout_error), "worker_timeout");
    f.empty()
}

#[tokio::test]
async fn jsonl_quotas_cover_request_worker_and_proxy_with_no_duplicate_delivery() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let token = Cancellation::default();
    let request = json!({"source":"def run(arguments): return 'x'*70000"});
    let large = f.worker.run(request.clone(), unused(), &token).await?;
    assert_eq!(large["result"].as_str().unwrap().len(), 70_000);
    let limits = WorkerLimits {
        max_frame_bytes: 8192,
        ..Default::default()
    };
    let limited = f.worker.clone().with_limits(limits)?;
    for request in [request, json!({"source":"x".repeat(9000)})] {
        let failure = limited.run(request, unused(), &token).await.unwrap_err();
        assert_eq!(error_code(&failure), "worker_frame_quota");
    }
    let proxy_script = r#"
message=dict(schema=req["schema"],type="proxy_call",request_id="once",proxy="tools.act",arguments={})
print(json.dumps(message))
input()
print(json.dumps(message))
input()
"#;
    let sender = f.script(proxy_script)?.with_limits(limits)?;
    let request = json!({"proxy_contracts":{"tools.act":{"parameters":[]}}});
    for (size, expected) in [(8192, "worker_frame_quota"), (1, "worker_protocol")] {
        let calls = Arc::new(Mutex::new(0));
        let counted = calls.clone();
        let proxy: ProxyHandler = Arc::new(move |_, _| {
            *counted.lock().unwrap() += 1;
            Box::pin(async move { Ok(json!({"ok":true,"result":"x".repeat(size)})) })
        });
        let failure = sender
            .run(request.clone(), proxy, &token)
            .await
            .unwrap_err();
        assert_eq!(error_code(&failure), expected);
        assert_eq!(*calls.lock().unwrap(), 1);
    }
    let unmounted = sender.run(json!({}), unused(), &token).await.unwrap_err();
    assert_eq!(error_code(&unmounted), "worker_protocol");
    for (source, code) in [
        ("sys.stdout.buffer.write(b'\\xff\\n')", "worker_protocol"),
        ("sys.stdout.buffer.write(b'{}')", "worker_protocol"),
        ("print('unframed output')", "worker_protocol"),
        ("sys.exit(2)", "worker_crash"),
    ] {
        let failure = f
            .script(source)?
            .run(json!({}), unused(), &token)
            .await
            .unwrap_err();
        assert_eq!(error_code(&failure), code);
    }
    f.empty()
}

#[tokio::test]
async fn candidate_named_external_pid_is_checked_without_terminating_it() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let pid = std::process::id();
    let failure = f
        .worker
        .run(
            json!({
                "mode":"execute","source":"def run(arguments): return {'pid': arguments['host']}",
                "arguments":{"host":pid}
            }),
            unused(),
            &Cancellation::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&failure), "worker_cleanup");
    assert!(failure.to_string().contains(&pid.to_string()));
    assert!(identity::birth(pid).is_ok());
    f.empty()
}

#[test]
fn unconfigured_or_missing_frozen_worker_fails_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let error = MutationWorkerClient::packaged(&dir.path().join("missing"), dir.path())
        .err()
        .unwrap();
    assert_eq!(error_code(&error), "worker_unavailable");
    assert!(MutationWorkerClient::new(dir.path(), vec![]).is_err());
    Ok(())
}
