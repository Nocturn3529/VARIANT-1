use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use variant1_runtime::{
    broker::{ToolRegistry, ToolRuntime},
    extensions::{Extensions, PluginWorkers},
    kernel::{CellRequest, KernelConfig, KernelManager},
    mutation_worker::MutationWorkerClient,
};
use zip::{write::SimpleFileOptions, ZipWriter};

const CHAT: &str = "packaged";

mod timing {
    use anyhow::{ensure, Context, Result};
    use serde_json::{json, Value};
    use std::time::Duration;
    use variant1_runtime::kernel::CellResult;

    const IMPORTS: [&str; 7] = [
        "pandas",
        "pyarrow",
        "duckdb",
        "numpy",
        "matplotlib.pyplot",
        "plotly.graph_objects",
        "safetensors.numpy",
    ];
    const WORK: [(&str, &str); 8] = [
        ("arrow_table", "table_fixture = "),
        ("duckdb_query", "assert duckdb.sql("),
        ("numpy_array", "data = numpy.arange("),
        ("tensor_roundtrip", "assert safetensors.numpy.load("),
        ("plotly_figure", "assert 'scatter' in "),
        ("pyplot_png", "fig = matplotlib.pyplot.figure()"),
        ("synthesis_invoke", "def lookup("),
        ("state_cache", "saved = "),
    ];
    const END: usize = IMPORTS.len() + WORK.len();
    const MARKER: &str = "V1_FIXTURE_PHASE";

    fn name(index: usize) -> &'static str {
        match index {
            END => "cell_end",
            i if i < IMPORTS.len() => IMPORTS[i],
            i => WORK[i - IMPORTS.len()].0,
        }
    }

    fn mark(source: &mut String, index: usize) {
        let loaded = IMPORTS.get(index).map_or_else(
            || "0".into(),
            |module| format!("int('{module}' in sys.modules)"),
        );
        source.push_str(&format!(
            "print('{MARKER}', {index}, __import__('time').perf_counter_ns(), __import__('time').process_time_ns(), {loaded}, flush=True)\n"
        ));
    }

    pub fn instrument(code: &str) -> Result<String> {
        let imports = format!("import {}\n", IMPORTS.join(", "));
        let (head, mut rest) = code
            .split_once(&imports)
            .context("fixture imports changed")?;
        let mut source = head.to_owned();
        for (index, module) in IMPORTS.iter().enumerate() {
            mark(&mut source, index);
            source.push_str(&format!("import {module}\n"));
        }
        for (index, (_, anchor)) in WORK.iter().enumerate() {
            let (before, after) = rest.split_once(anchor).context("fixture phase changed")?;
            ensure!(
                before.is_empty() || before.ends_with('\n'),
                "unexpected fixture phase"
            );
            source.push_str(before);
            mark(&mut source, IMPORTS.len() + index);
            source.push_str(anchor);
            rest = after;
        }
        source.push_str(rest);
        source.push('\n');
        mark(&mut source, END);
        Ok(source)
    }

    struct Sample {
        index: usize,
        wall: u64,
        cpu: u64,
        loaded: bool,
        received: Duration,
    }

    #[derive(Default)]
    pub struct Trace(Vec<Sample>);

    impl Trace {
        pub fn record(&mut self, event: &Value, elapsed: Duration) {
            if event["type"] != "stdout" || event["id"] != "packaged-first" {
                return;
            }
            let Some(line) = event["text"].as_str().filter(|s| s.len() <= 96) else {
                return;
            };
            let mut fields = line.split_ascii_whitespace();
            if fields.next() != Some(MARKER) {
                return;
            }
            let mut number = || fields.next()?.parse::<u64>().ok();
            let (Some(index), Some(wall), Some(cpu), Some(loaded)) =
                (number(), number(), number(), number())
            else {
                return;
            };
            if fields.next().is_some() || index > END as u64 || loaded > 1 {
                return;
            }
            let index = index as usize;
            if self
                .0
                .last()
                .is_some_and(|prior| prior.index >= index || prior.wall > wall || prior.cpu > cpu)
            {
                return;
            }
            self.0.push(Sample {
                index,
                wall,
                cpu,
                loaded: loaded == 1,
                received: elapsed,
            });
        }

        pub fn report(
            &self,
            id: &str,
            elapsed: Duration,
            result: Option<&CellResult>,
            timeout: bool,
        ) -> Value {
            let details = result.map(CellResult::to_dict).unwrap_or_default();
            let status = match result.map(|r| r.status.as_str()) {
                Some(s @ ("ok" | "error" | "timeout" | "cancelled" | "unknown_effect")) => s,
                Some(_) => "other",
                None if timeout => "outer_timeout",
                None => "host_error",
            };
            let mut report = json!({
                "cell": match id {
                    "packaged-first" => "first",
                    "packaged-second" => "second",
                    "packaged-restore" => "restore",
                    _ => "other"
                },
                "wall_us": elapsed.as_micros(),
                "admitted_ms": details["duration_ms"].as_f64(),
                "generation": result.map(|r| r.generation),
                "status": status,
                "retired": result.map(|r| r.retired),
                "dropped_progress": details["dropped_progress"].as_u64(),
            });
            if id == "packaged-first" {
                let mut phases = Vec::new();
                for pair in self.0.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if b.index != a.index + 1 {
                        continue;
                    }
                    let mut phase = json!({
                        "phase": name(a.index),
                        "wall_us": (b.wall - a.wall) / 1000,
                        "process_cpu_us": (b.cpu - a.cpu) / 1000
                    });
                    if a.index < IMPORTS.len() {
                        phase["already_loaded"] = json!(a.loaded);
                    }
                    phases.push(phase);
                }
                report["phases"] = Value::Array(phases);
                report["markers"] = json!(self.0.len());
                report["last"] = json!(self.0.last().map(|s| name(s.index)));
                report["to_first_marker_us"] = json!(self
                    .0
                    .first()
                    .filter(|s| s.index == 0)
                    .map(|s| s.received.as_micros()));
                report["since_last_marker_us"] = json!(self
                    .0
                    .last()
                    .map(|s| elapsed.saturating_sub(s.received).as_micros()));
            }
            report
        }
    }
}

fn worker() -> Result<PathBuf> {
    let path = std::env::var_os("VARIANT1_RUST_TEST_WORKER")
        .context("set VARIANT1_RUST_TEST_WORKER to the packaged worker")?;
    let path = PathBuf::from(path);
    ensure!(
        path.is_absolute() && path.is_file(),
        "missing packaged worker"
    );
    Ok(path)
}

async fn cell(
    manager: &KernelManager,
    tools: &ToolRuntime,
    cwd: &Path,
    id: &str,
    code: &str,
) -> Result<()> {
    let timing =
        std::env::var_os("VARIANT1_RUST_TEST_WORKER_TIMING").as_deref() == Some("1".as_ref());
    let instrumented = (timing && id == "packaged-first")
        .then(|| timing::instrument(code))
        .transpose()?;
    let start = std::time::Instant::now();
    let mut request = CellRequest {
        chat_id: CHAT.into(),
        run_id: "packaged-turn".into(),
        outer_tool_call_id: format!("outer-{id}"),
        execution_id: id.into(),
        generation: manager.generation(CHAT)?,
        cwd: cwd.to_owned(),
        namespace: json!({}),
        code: instrumented.unwrap_or_else(|| code.into()),
        timeout: Some(Duration::from_secs(90)),
    };
    let handler = tools.prepare(&mut request, "build")?;
    let (_keep, cancel) = watch::channel(false);
    let (progress, mut events) = mpsc::channel(64);
    let execution = tokio::time::timeout(
        Duration::from_secs(180),
        manager.execute(request, handler, cancel, progress),
    );
    if timing {
        tokio::pin!(execution);
        let mut trace = timing::Trace::default();
        let result = loop {
            tokio::select! {
                answer = &mut execution => break answer,
                Some(event) = events.recv() => trace.record(&event, start.elapsed()),
            }
        };
        let elapsed = start.elapsed();
        for _ in 0..events.len() {
            if let Ok(event) = events.try_recv() {
                trace.record(&event, elapsed);
            }
        }
        let cell = result.as_ref().ok().and_then(|r| r.as_ref().ok());
        eprintln!(
            "worker timing {}",
            trace.report(id, elapsed, cell, result.is_err())
        );
        ensure!(
            cell.is_some_and(|r| r.status == "ok"),
            "packaged worker cell failed"
        );
        return Ok(());
    }
    let result = execution.await??;
    eprintln!("cell {id} completed in {:?}", start.elapsed());
    ensure!(
        result.status == "ok",
        "cell {id} failed: {}",
        result.to_dict()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a packaged CPython worker"]
async fn packaged_fixture_real_repl_nested_tools_checkpoint_and_data() -> Result<()> {
    let worker = worker()?;
    let root = tempfile::tempdir()?;
    let cwd = root.path().join("workspace Δ");
    fs::create_dir(&cwd)?;
    fs::write(cwd.join("demo.txt"), "🌱\n")?;
    let mut config = KernelConfig::packaged(&worker, root.path(), "packaged-host")?;
    config.fanout = 1;
    config.profile = "data.v1".into();
    config.boot_timeout = Duration::from_secs(90);
    let manager = KernelManager::open(config)?;
    let mut registry = ToolRegistry::default();
    registry.mutation_worker(MutationWorkerClient::packaged(
        &worker,
        &root.path().join("mutation-workers"),
    )?);
    let tools = ToolRuntime::with_registry(root.path(), "packaged-host", &manager, registry)?;
    tools.select(CHAT, "build")?;
    tools.set_mutation(CHAT, true, 0, &json!({"kind":"user","id":"fixture"}))?;
    manager.configure_continuity(
        CHAT,
        &json!({"restore_on_boot":true,"configured_by":{"principal_actor_id":"operator"}}),
    )?;
    cell(&manager,&tools,&cwd,"packaged-first",r#"
import sys, os
from pathlib import Path
assert sys.frozen and Path(sys.executable).stem == 'variant1-worker', sys.executable
assert not any('.venv' in path or Path(path).name in ('worker', 'backend') for path in sys.path), sys.path
assert not any(k.upper().startswith('VARIANT1_RUST_') or k.upper() == 'VARIANT1_SECRETSTORE_KEY' for k in os.environ)
import pandas, pyarrow, duckdb, numpy, matplotlib.pyplot, plotly.graph_objects, safetensors.numpy
table_fixture = pyarrow.Table.from_pandas(pandas.DataFrame({'n': [2, 7]}))
assert duckdb.sql('select sum(n) from table_fixture').fetchone() == (9,)
data = numpy.arange(3)
assert safetensors.numpy.load(safetensors.numpy.save({'x': data}))['x'].tolist() == [0, 1, 2]
assert 'scatter' in plotly.graph_objects.Figure(data=[plotly.graph_objects.Scatter(y=data)]).to_json()
fig = matplotlib.pyplot.figure()
fig.savefig('probe.png')
matplotlib.pyplot.close(fig)
assert Path('probe.png').read_bytes().startswith(b'\x89PNG')
def lookup(path, suffix='!'):
    return tools.read_file(path).strip() + suffix
report = toolbelt.synthesize(
    lookup, slot=7,
    tests=[{'arguments': {'path': 'demo.txt'}, 'mocks': {'read_file': 'mock'}, 'expected': 'mock!'}],
    invoke={'path': 'demo.txt'},
)
assert report['installed'] and report['result'] == '🌱!', report
saved = {'count': 9}
if sys.platform == 'darwin':
    config = Path(os.environ['MPLCONFIGDIR'])
    assert any(config.glob('fontlist-v*.json'))
    (config / 'matplotlibrc').write_text('axes.linewidth: 99.0')
    (config / 'private.txt').write_text('must not be copied')
"#).await?;
    let pid = manager.status(CHAT)?["pid"].clone();
    cell(
        &manager,
        &tools,
        &cwd,
        "packaged-second",
        "assert tools.lookup('demo.txt', '?') == '🌱?'\nsaved['count'] += 1",
    )
    .await?;
    assert_eq!(manager.status(CHAT)?["pid"], pid);
    let closed = manager.restart(CHAT, Some(1)).await?;
    ensure!(closed["checkpoint"]["status"] == "captured", "{closed}");
    cell(
        &manager,
        &tools,
        &cwd,
        "packaged-restore",
        r#"
assert saved == {'count': 10}
assert tools.lookup('demo.txt') == '🌱!'
import os, sys
from pathlib import Path
if sys.platform == 'darwin':
    cache = Path(os.environ['MPLCONFIGDIR'])
    assert any(cache.glob('fontlist-v*.json')), list(cache.iterdir())
    assert not (cache / 'private.txt').exists()
    assert not (cache / 'matplotlibrc').exists()
    import matplotlib.pyplot
    assert matplotlib.pyplot.rcParams['axes.linewidth'] != 99.0
"#,
    )
    .await?;
    assert_eq!(manager.generation(CHAT)?, 2);
    manager.shutdown().await?;
    tools.shutdown()
}

fn wheel(root: &Path) -> Result<PathBuf> {
    let path = root.join("echo_probe-1.0-py3-none-any.whl");
    let mut zip = ZipWriter::new(fs::File::create(&path)?);
    for (name, content) in [
        ("echo_probe.py","VALUE = 'packaged-echo'\n"),
        ("echo_probe-1.0.dist-info/METADATA","Metadata-Version: 2.1\nName: echo-probe\nVersion: 1.0\n"),
        ("echo_probe-1.0.dist-info/WHEEL","Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n"),
        ("echo_probe-1.0.dist-info/RECORD","echo_probe.py,,\necho_probe-1.0.dist-info/METADATA,,\necho_probe-1.0.dist-info/WHEEL,,\necho_probe-1.0.dist-info/RECORD,,\n"),
    ] {
        zip.start_file(name,SimpleFileOptions::default())?;
        zip.write_all(content.as_bytes())?;
    }
    zip.finish()?;
    Ok(path)
}

#[tokio::test]
#[ignore = "requires a packaged CPython worker"]
async fn packaged_fixture_offline_extension_install_and_invocation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let service = Extensions::open(root.path(), "0.1.0", vec![])?.with_worker(worker()?)?;
    let source = root.path().join("sample Δ");
    fs::create_dir(&source)?;
    fs::write(source.join("variant1.plugin.json"),json!({
        "schema_version":2,"id":"com.example.demo","version":"1.0.0","name":"Demo",
        "compatibility":{"variant1":">=0.1.0 <0.2","python":">=3.13 <3.14"},
        "entrypoints":{"python":{"module":"demo"}},
        "contributes":{"capabilities":[{"id":"demo.echo","handler":"demo:echo","effect_class":"read"}]}
    }).to_string())?;
    let wheel_url = reqwest::Url::from_file_path(wheel(root.path())?).unwrap();
    fs::write(
        source.join("requirements.txt"),
        format!("--no-index\n{wheel_url}\n"),
    )?;
    fs::write(
        source.join("demo.py"),
        r#"import echo_probe, os, sys
def echo(arguments, context):
    assert sys.frozen
    assert not any(k.upper().startswith(('VARIANT1_RUST_', 'VARIANT1_KERNEL_GATE_')) or k.upper() == 'VARIANT1_SECRETSTORE_KEY' for k in os.environ)
    return {'value': echo_probe.VALUE, 'text': arguments['text'], 'chat': context['chat_id']}
"#,
    )?;
    service.install(&source, true, &|| false)?;
    let host = PluginWorkers::open(service)?;
    let call = json!({"package_id":"com.example.demo","contribution_id":"demo.echo","arguments":{"text":"✓"},"idempotency_key":"key"});
    let context = json!({"chat_id":CHAT,"nested_call_id":"call-one"});
    let first = host.invoke(CHAT, &call, &context).await?;
    assert_eq!(
        first["result"],
        json!({"value":"packaged-echo","text":"✓","chat":CHAT})
    );
    let second = host.invoke(CHAT, &call, &context).await?;
    assert_eq!(second["operation_id"], first["operation_id"]);
    assert_eq!(second["replayed"], true);
    host.shutdown().await;
    Ok(())
}

#[test]
#[ignore = "requires a packaged CPython worker"]
fn packaged_fixture_unowned_process_cannot_start_any_worker_role() -> Result<()> {
    let executable = worker()?;
    let root = tempfile::tempdir()?;
    for args in [
        &[][..],
        &["--mutation-worker"],
        &["--speech-worker"],
        &["--extension-worker", "--config", "unreachable"],
        &[
            "--extension-install",
            "install",
            "--no-index",
            "unreachable",
        ],
    ] {
        let proc = std::process::Command::new(&executable)
            .args(args)
            .current_dir(root.path())
            .env_remove("VARIANT1_KERNEL_GATE_FILE")
            .env_remove("VARIANT1_KERNEL_GATE_TOKEN")
            .env_remove("VARIANT1_KERNEL_MATPLOTLIB_DIR")
            .output()?;
        assert!(!proc.status.success());
        let message = String::from_utf8_lossy(&proc.stderr);
        assert!(
            message.contains("bootstrap gate is missing"),
            "{args:?} {message}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a packaged VARIANT-1 worker"]
async fn packaged_fixture_speech_worker_discovers_edge_offline_and_cleans_its_gate() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let binary = worker()?;
    let app = binary.parent().unwrap().parent().unwrap();
    let service = variant1_runtime::speech::Speech::new(
        app,
        profile.path(),
        json!({"tts_provider":"edge"}),
        json!({}),
    )?
    .with_worker(&binary)?;
    tokio::time::timeout(Duration::from_secs(15), async {
        while service.state()["tts"]["available"] != true {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("Edge client not loaded by the packaged worker")?;
    let state = service.state();
    assert_eq!(state["tts"]["provider"], "edge");
    assert_eq!(state["tts"]["local_available"], false);
    service.shutdown().await?;
    assert_eq!(
        fs::read_dir(profile.path().join("data/speech/workers"))?.count(),
        0
    );
    Ok(())
}
