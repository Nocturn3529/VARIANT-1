use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs,
    io::Cursor,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch, Notify},
    time::timeout,
};
use variant1_runtime::{
    bridge::Cancellation,
    broker::{worker_runtime_id, ToolCall, ToolRegistry, ToolRuntime},
    computer::Computer,
    kernel::{CellRequest, CellResult, KernelConfig, KernelManager},
};

const LIMIT: Duration = Duration::from_secs(30);
const LIST_AND_OBSERVE: &str = r#"
windows = computer.list_windows('editor')
assert len(windows) == 1 and windows[0]['window_id'] == 'cua:41:7'
assert 'birth' not in windows[0] and 'executable' not in windows[0]
v = computer.observe(windows[0], False, True)
assert v.text_included and not v.screenshot_included and v.controls[0]['id'] == 0
"#;
const REJECT: &str = r#"
def refused(fn, uncertain=False):
    try:
        fn()
    except RuntimeError as exc:
        assert exc.receipt['status'] == ('unknown_effect' if uncertain else 'failed'), (exc, exc.receipt)
        assert (exc.code == 'unknown_effect') == uncertain
        return str(exc)
    raise AssertionError('unsafe input admitted')
"#;

fn record() -> Value {
    json!({"window_id":"cua:41:7","app":"cua-app:41","title":"Editor","hwnd":7,"pid":41,
        "bounds":[-8,4,-5,6],"foreground":true,"minimized":false,"live":true,
        "birth":123456.75,"executable":"fixture-editor"})
}

#[derive(Default)]
struct Driver {
    png: Vec<u8>,
    calls: Mutex<Vec<Value>>,
    images: Mutex<Vec<Value>>,
    pending: Mutex<Option<Cancellation>>,
    started: Notify,
}

impl Driver {
    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }

    async fn respond(&self, call: ToolCall, request: Value, cancel: Cancellation) -> Result<Value> {
        self.calls.lock().unwrap().push(request.clone());
        ensure!(
            request["schema"] == "variant1.desktop-operation.v1"
                && request["action"] == call.args["operation"]
                && request["binding"]["chat_id"] == call.chat_id
                && request["binding"]["run_id"] == call.run_id
                && request["binding"]["generation"] == call.generation
                && call.origin["chat_id"] == call.chat_id
                && call.origin["run_id"] == call.run_id
                && call.owner["scope"]["kernel_generation"] == call.generation
                && !cancel.is_cancelled()
        );
        let action = &request["action"];
        let details = &request["details"];
        let id = &request["operation_id"];
        ensure!(id.as_str().is_some_and(|s| s.len() == 32));
        if action == "list_windows" {
            let mut other = record();
            other["window_id"] = "cua:41:9".into();
            other["hwnd"] = 9.into();
            other["title"] = "Other".into();
            other["executable"] = "fixture-other".into();
            other["foreground"] = false.into();
            return Ok(json!({"ok":true,"operation_id":id,"windows":[record(),other]}));
        }
        ensure!(request["binding"]["window"] == record());
        let mut reply = json!({"ok":true,"operation_id":id,"window":record(),
            "view":{"width":3,"height":2,"snapshot_id":"private-snapshot","controls":[]}});
        if details["include_text"] == true {
            reply["view"]["controls"] = json!([{"name":"Save","role":"Button","ref":"private-token",
                "bounds":[0,0,2,1],"actionable":true}]);
        }
        if details["include_screenshot"] == true {
            reply["data_b64"] = STANDARD.encode(&self.png).into();
            if call.origin["cell_execution_id"] == "malformed-image" {
                reply["view"]["width"] = 4.into();
            }
        }
        if action != "observe" && action != "focus" {
            ensure!(request["binding"]["snapshot_id"] == "private-snapshot");
            reply["input_sent"] = true.into();
            let cell = call.origin["cell_execution_id"].as_str().unwrap();
            match cell {
                "denied" | "stale" | "uncertain" => {
                    return Ok(json!({"operation_id":id,"ok":false,"phase":cell}));
                }
                "contradiction" => {
                    return Ok(
                        json!({"operation_id":id,"ok":false,"phase":"denied","input_sent":true}),
                    )
                }
                "false-success" => reply["effect"] = "refused".into(),
                "truncated-image" => {
                    reply["data_b64"] = STANDARD.encode(&self.png[..self.png.len() - 1]).into()
                }
                "mismatch" => reply["operation_id"] = "wrong".into(),
                "replaced" => reply["window"]["birth"] = 123457.75.into(),
                "cancel" | "revoke" => {
                    *self.pending.lock().unwrap() = Some(cancel);
                    self.started.notify_one();
                    return std::future::pending().await;
                }
                _ => (),
            }
        }
        Ok(reply)
    }
}

struct Fixture {
    driver: Arc<Driver>,
    computer: Computer,
    manager: KernelManager,
    tools: ToolRuntime,
    temp: tempfile::TempDir,
}

impl Fixture {
    fn open() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let python = if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        };
        if !app.join(python).is_file() {
            eprintln!("Skipping computer worker cases without checkout Python");
            return Ok(None);
        }
        let temp = tempfile::tempdir()?;
        fs::create_dir(temp.path().join("project"))?;
        let mut config = KernelConfig::source(app, temp.path(), "computer-test")?;
        config.checkpoint_enabled = false;
        let manager = KernelManager::open(config)?;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png)?;
        let driver = Arc::new(Driver {
            png: png.into_inner(),
            ..Default::default()
        });
        let callback = driver.clone();
        let delivery = driver.clone();
        let computer = Computer::new(manager.artifacts()?, move |call, request, cancel| {
            let driver = callback.clone();
            Box::pin(async move { driver.respond(call, request, cancel).await })
        })
        .with_image_delivery(move |call, image| {
            delivery.images.lock().unwrap().push(json!([
                call.chat_id,
                call.args["operation"],
                image
            ]));
            Ok(())
        });
        let mut registry = ToolRegistry::default();
        computer.register(&mut registry)?;
        let tools = ToolRuntime::with_registry(temp.path(), "computer-test", &manager, registry)?;
        Ok(Some(Self {
            driver,
            computer,
            manager,
            tools,
            temp,
        }))
    }

    fn request(&self, chat: &str, id: &str, code: &str) -> Result<CellRequest> {
        Ok(CellRequest {
            chat_id: chat.into(),
            run_id: "run".into(),
            generation: self.manager.generation(chat)?,
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            cwd: self.temp.path().join("project"),
            namespace: json!({}),
            code: code.into(),
            timeout: Some(LIMIT),
        })
    }

    async fn execute(
        &self,
        mut cell: CellRequest,
        cancel: watch::Receiver<bool>,
    ) -> Result<CellResult> {
        let handler = self.tools.prepare(&mut cell, "explore")?;
        let (tx, _events) = mpsc::channel(32);
        self.manager.execute(cell, handler, cancel, tx).await
    }

    async fn cell(&self, chat: &str, id: &str, code: &str) -> Result<String> {
        let (_keep, cancel) = watch::channel(false);
        let result = self.execute(self.request(chat, id, code)?, cancel).await?;
        ensure!(result.status == "ok", "{}", result.to_dict());
        Ok(result.text.trim().into())
    }

    fn statuses(&self, cell: &str) -> Result<Vec<String>> {
        let db = Connection::open_with_flags(
            self.temp
                .path()
                .join("data/astb/kernel-tool-receipts.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut query = db.prepare("SELECT o.status FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id)
            WHERE a.capability='computer' AND json_extract(a.origin,'$.cell_execution_id')=? ORDER BY a.rowid")?;
        let statuses = query
            .query_map([cell], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(statuses)
    }

    async fn close(self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

#[tokio::test]
async fn computer_approval_binds_exact_view_control_and_scoped_image() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let code = format!(
        r#"{REJECT}
import json
windows = computer.list_windows('editor')
assert len(windows) == 1
v = computer.observe(windows[0], True, True)
assert v.image.read_bytes().startswith(b'\x89PNG') and v.image.size == len(v.image.read_bytes())
assert v.screenshot['width'] == 3 and v.coordinate_space == 'screenshot'
target = v.find_controls(name='Save')[0]
assert target['id'] == 0 and 'private-token' not in str(dict(v))
assert all(field not in v.window for field in ('birth', 'executable'))
refused(lambda: computer.click(dict(v, id="forged"), target))
refused(lambda: computer.click(dict(v, hwnd=33), target))
refused(lambda: computer.click(dict(v, window=dict(v.window, title='other')), target))
refused(lambda: computer.click(v, dict(target, name='Erase')))
refused(lambda: computer.click(v, target, x=0, y=1))
refused(lambda: computer.click(v, x=3,y=0))
after = computer.click(v, target, action='invoke')
assert after.input_sent and after.action_status == 'sent' and after.id != v.id
refused(lambda: computer.click(v, target))
refused(lambda: computer.click(after, target))
print(json.dumps([v.id, target['ref'], after.id, v.screenshot['image_ref']]))
"#
    );
    let data: Value = serde_json::from_str(&f.cell("alpha", "approve", &code).await?)?;
    let requests = f.driver.calls();
    assert_eq!(requests.len(), 3);
    let window =
        json!({"app":"fixture-editor","title":"Editor","pid":41,"hwnd":7,"window_id":"cua:41:7"});
    assert_eq!(
        requests[0]["details"],
        json!({"window":null,"target":null,"view_id":null,"input":{"query":"editor"},
        "include_text":false,"include_screenshot":false})
    );
    assert_eq!(
        requests[1]["details"],
        json!({"window":window,"target":null,"view_id":null,"input":{},
        "include_text":true,"include_screenshot":true})
    );
    assert_eq!(
        requests[2]["details"],
        json!({"window":window,"target":{"ref":data[1],"name":"Save","role":"Button"},
        "view_id":data[0],"input":{"action":"invoke"},"include_text":true,"include_screenshot":true})
    );
    assert_eq!(
        requests[2]["binding"],
        json!({"chat_id":"alpha","run_id":"run","generation":1,"window":record(),"snapshot_id":"private-snapshot",
        "width":3,"height":2,"target":"private-token"})
    );
    assert_ne!(requests[1]["operation_id"], requests[2]["operation_id"]);
    let image = data[3].as_str().context("screenshot reference")?;
    assert_eq!(
        f.manager.artifacts()?.read_bytes_scoped(image, "alpha")?,
        f.driver.png
    );
    assert!(f
        .manager
        .artifacts()?
        .read_bytes_scoped(image, "beta")
        .is_err());
    let forged =
        json!({"schema":"variant1.desktop-view-result.v2","window_id":"cua:41:7","id":data[2]});
    f.cell(
        "beta",
        "foreign",
        &format!("{REJECT}\n{LIST_AND_OBSERVE}\nrefused(lambda: computer.click({forged},0))\n"),
    )
    .await?;
    assert_eq!(f.driver.calls().len(), 5);
    assert_eq!(f.statuses("foreign")?, ["ok", "ok", "failed"]);
    f.computer.finish("alpha", "run");
    f.cell(
        "alpha",
        "finished",
        "refused(lambda: computer.click(after,0))\n",
    )
    .await?;
    assert_eq!(f.driver.calls().len(), 5);
    f.cell("beta","malformed-image","windows = computer.list_windows('Editor')\nrefused(lambda: computer.observe(windows[0]))\n").await?;
    assert_eq!(f.statuses("malformed-image")?, ["ok", "failed"]);
    assert!(f
        .manager
        .artifacts()?
        .read_bytes_scoped(image, "beta")
        .is_err());
    let delivered = json!({"media_type":"image/png","data_b64":STANDARD.encode(&f.driver.png)});
    assert_eq!(
        *f.driver.images.lock().unwrap(),
        [
            json!(["alpha", "observe", delivered]),
            json!(["alpha", "click", delivered])
        ]
    );
    f.close().await
}

#[tokio::test]
async fn numeric_control_ids_bind_to_the_current_view() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let code = r#"
computer.list_windows()
v = computer.focus('Editor')
v = computer.click(v, '0')
v = computer.click(v, {'backend_key':'0'})
assert v.input_sent
"#;
    f.cell("alpha", "numeric", code).await?;
    let calls = f.driver.calls();
    assert_eq!(calls.len(), 4);
    assert_ne!(
        calls[2]["details"]["view_id"],
        calls[3]["details"]["view_id"]
    );
    for request in &calls[2..] {
        assert_eq!(request["binding"]["target"], "private-token");
        assert_eq!(request["details"]["target"]["name"], "Save");
    }
    f.close().await
}

#[tokio::test]
async fn only_visible_and_bounded_gestures_reach_the_approval_callback() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    let code = format!(
        r#"{REJECT}
{LIST_AND_OBSERVE}
refused(lambda: computer.type_text(v, 'hidden\nline'))
refused(lambda: computer.type_text(v, 'abc\u202edef'))
refused(lambda: computer.press_key(v, 'unknown-key'))
refused(lambda: computer.scroll(v, 0, 1, 0))
refused(lambda: computer.drag(v, 0, 0, 3, 1))
v = computer.type_text(v, 'literal Ω')
v = computer.press_key(v, ['CTRL','A'])
v = computer.set_value(v, 0, '')
v = computer.scroll(v, 1, 0, -100)
v = computer.drag(v, 1, 0, 2, 1)
assert v.input_sent
"#
    );
    f.cell("alpha", "gestures", &code).await?;
    let expected = [
        ("type_text", json!({"text":"literal Ω"})),
        ("press_key", json!({"keys":["CTRL","A"]})),
        ("set_value", json!({"value":""})),
        ("scroll", json!({"x":1,"y":0,"delta":-100})),
        ("drag", json!({"from_x":1,"from_y":0,"to_x":2,"to_y":1})),
    ];
    let calls = f.driver.calls();
    assert_eq!(calls.len(), 2 + expected.len());
    for (call, (action, input)) in calls[2..].iter().zip(expected) {
        assert_eq!(call["action"], action);
        assert_eq!(call["details"]["input"], input);
        assert_eq!(call["details"]["include_screenshot"], false);
        assert_eq!(
            call["binding"]["target"] == "private-token",
            action == "set_value"
        );
    }
    assert!(f.driver.images.lock().unwrap().is_empty());
    f.close().await
}

#[tokio::test]
async fn rejected_and_uncertain_delivery_consume_the_view_without_retry() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    for mode in [
        "denied",
        "stale",
        "uncertain",
        "mismatch",
        "replaced",
        "contradiction",
        "false-success",
        "truncated-image",
    ] {
        let unknown = !matches!(mode, "denied" | "stale");
        let expected = if unknown { "unknown_effect" } else { "failed" };
        let before = f.driver.calls().len();
        f.cell(
            "alpha",
            mode,
            &format!(
                r#"{REJECT}
{LIST_AND_OBSERVE}
message = refused(lambda: computer.click(v,x=1,y=0), {})
refused(lambda: computer.click(v,x=1,y=0))
assert ('No input was sent' in message) == {}
"#,
                if unknown { "True" } else { "False" },
                if unknown { "False" } else { "True" }
            ),
        )
        .await?;
        assert_eq!(f.statuses(mode)?, ["ok", "ok", expected, "failed"]);
        let calls = f.driver.calls();
        assert_eq!(calls.len(), before + 3);
        assert_eq!(
            calls[before + 2]["details"]["input"],
            json!({"x":1,"y":0,"button":"left","count":1})
        );
    }
    f.close().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_or_revoking_pending_delivery_invalidates_the_view_before_reuse() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    for mode in ["cancel", "revoke"] {
        let (stop, cancel) = watch::channel(false);
        let code =
            format!("{LIST_AND_OBSERVE}\nawait computer.click.async_(v,0)\nlate_delivery=True");
        let request = f.request("alpha", mode, &code)?;
        let (result, ()) = timeout(LIMIT, async {
            tokio::join!(f.execute(request, cancel), async {
                f.driver.started.notified().await;
                if mode == "cancel" {
                    stop.send_replace(true);
                } else {
                    f.computer.revoke("alpha");
                }
            })
        })
        .await?;
        let result = result?;
        assert_eq!(
            result.status,
            if mode == "cancel" {
                "cancelled"
            } else {
                "error"
            },
            "{}",
            result.to_dict()
        );
        assert!(f
            .driver
            .pending
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .is_cancelled());
        assert_eq!(f.statuses(mode)?, ["ok", "ok", "unknown_effect"]);
        let count = f.driver.calls().len();
        f.cell("alpha",&format!("after-{mode}"),&format!("{REJECT}\nassert 'late_delivery' not in globals()\nrefused(lambda: computer.click(v,0))\n")).await?;
        assert_eq!(f.driver.calls().len(), count);
    }
    f.close().await
}

#[tokio::test]
async fn registered_computer_is_absent_from_automation_and_child_workers() -> Result<()> {
    let Some(f) = Fixture::open()? else {
        return Ok(());
    };
    for (source, key, parent) in [
        ("automation", "fixture", None),
        ("child", "childchat_fixture", Some("alpha")),
    ] {
        f.tools.worker_assignment(source, key, parent)?;
        let chat = worker_runtime_id(source, key)?;
        let mut cell = f.request(
            &chat,
            source,
            r#"
assert 'computer' not in globals() and not hasattr(tools,'computer')
toolbelt.mount('build')
toolbelt.mount('explore')
assert 'computer' not in globals() and not hasattr(tools,'computer')
"#,
        )?;
        assert!(f.tools.prepare(&mut cell, "explore").is_err());
        let handler = f.tools.prepare_worker(&mut cell, "explore", source, key)?;
        let (_keep, cancel) = watch::channel(false);
        let (tx, _rx) = mpsc::channel(16);
        let result = f.manager.execute(cell, handler, cancel, tx).await?;
        assert_eq!(result.status, "ok", "{}", result.to_dict());
        assert!(f.statuses(source)?.is_empty());
    }
    assert!(f.driver.calls().is_empty());
    f.close().await
}
