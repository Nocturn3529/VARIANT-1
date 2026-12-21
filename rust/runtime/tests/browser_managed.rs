use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use variant1_runtime::{bridge::Cancellation, browser::BrowserRuntime};

#[cfg(windows)]
#[path = "browser_managed/windows.rs"]
mod windows;

const HTML: &str = r#"<!doctype html><meta charset=utf-8>
<title>Local Δ</title><h1>Browser fixture</h1>
<input id=f aria-label="Search"><button id=b>Apply</button>
<input disabled aria-label="Disabled"><div id=r></div>
<select id=t aria-label="Paint" multiple><option value="r">Red</option><option value="b">Blue</option><option disabled>Off</option></select>
<p id=hit></p>
<script>
document.querySelector('#t').addEventListener('change', e=> document.querySelector('#hit').textContent = 'Paint '+Array.from(e.target.selectedOptions,o=>o.value).join('-'));
const field=document.getElementById('f'), result=document.getElementById('r');
result.innerText=localStorage.saved || 'Empty';
field.addEventListener('keydown',e=> {if(e.key==='Enter')result.innerText='Pressed '+field.value});
document.getElementById('b').onclick=()=>{
    if(confirm('Save fixture?')) localStorage.saved=result.innerText='Saved '+field.value;
};
</script>"#;

async fn page(html: &'static str) -> Result<String> {
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/page", server.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                if stream.read(&mut request).await.is_ok() {
                    let payload=format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",html.len(),html);
                    let _ = stream.write_all(payload.as_bytes()).await;
                }
            });
        }
    });
    Ok(url)
}

fn runtime(app: &Path, profile: &Path) -> Result<BrowserRuntime> {
    for key in [
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
    ] {
        ensure!(
            std::env::var_os(key).is_none(),
            "Run with browser storage overrides unset"
        );
    }
    Ok(BrowserRuntime::open(app, profile, false)?.loopback_only())
}

fn choice() -> Value {
    json!({"mode":"managed","headed":false,"record_sessions":true,"dialog_policy":"auto_accept",
        "evaluate_enabled":false,"command_timeout_s":20})
}

fn command(chat: &str, mut body: Value) -> Value {
    body["owner_chat_id"] = chat.into();
    body["run_id"] = "run".into();
    if body["action"] != "tabs" && body["action"] != "cleanup_run" && body.get("tab_id").is_none() {
        body["tab_id"] = "url:work".into();
    }
    body
}

async fn call(rt: &BrowserRuntime, chat: &str, body: Value) -> Result<Value> {
    let cmd = command(chat, body);
    let response = rt
        .execute(cmd.clone(), choice(), Cancellation::default())
        .await?;
    ensure!(
        response["ok"] == true,
        "{} failed {response}",
        cmd["action"]
    );
    Ok(response)
}

fn entry(read: &Value, name: &str) -> Result<String> {
    let target = read["elements"]
        .as_array()
        .context("no elements")?
        .iter()
        .find(|e| e["name"] == name)
        .context("missing element")?;
    Ok(target["ref"]
        .as_str()
        .context("missing reference")?
        .to_owned())
}

#[tokio::test]
async fn passive_catalog_and_rejections_never_start_or_rebind_a_profile() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join("operator-data");
    let rt = runtime(tmp.path(), &profile)?;
    assert_eq!(rt.available_catalog()["modes"], json!(["embedded"]));
    assert_eq!(rt.state("a", &choice()).await?["state"], "idle");
    assert!(rt.recordings("a")?.is_empty());
    assert_eq!(
        call(&rt, "a", json!({"action":"tabs"})).await?["tabs"],
        json!([])
    );
    assert_eq!(
        call(&rt, "a", json!({"action":"cleanup_run"})).await?["tabs"],
        json!([])
    );
    for body in [
        json!({"action":"connect"}),
        json!({"action":"read","max_elements":1001}),
        json!({"action":"read","max_elements":-1}),
        json!({"action":"read","max_elements":"1000"}),
        json!({"action":"navigate","url":"about:blank"}),
        json!({"action":"new_page","url":"file:///profile"}),
        json!({"action":"new_page","url":"about:blank","mode":"cdp"}),
        json!({"action":"new_page","url":"https://example.invalid/"}),
    ] {
        assert!(call(&rt, "a", body).await.is_err());
    }
    let cancel = Cancellation::default();
    cancel.cancel();
    let launch = command("a", json!({"action":"new_page","url":"about:blank"}));
    assert!(rt.execute(launch.clone(), choice(), cancel).await.is_err());
    let mut blocked = choice();
    blocked["allow_private_urls"] = false.into();
    assert!(rt
        .execute(
            command(
                "a",
                json!({"action":"new_page","url":"http://127.0.0.1:1/x"})
            ),
            blocked,
            Cancellation::default()
        )
        .await
        .is_err());
    rt.release("a").await?;
    rt.shutdown().await?;
    assert!(rt
        .execute(launch, choice(), Cancellation::default())
        .await
        .is_err());
    assert!(!profile.exists());
    Ok(())
}

async fn controls(rt: &BrowserRuntime, url: &str, view: &Value) -> Result<()> {
    let epoch = &view["state"]["document_epoch"];
    let wait = |state: &str, selector: &str, ms: u64| json!({"action":"wait","selector":selector,"condition":"element","state":state,"timeout_ms":ms,"document_epoch":epoch});
    for (state, selector) in [
        ("visible", "#t"),
        ("attached", "#f"),
        ("hidden", "#absent"),
        ("detached", "#absent"),
    ] {
        assert_eq!(
            call(rt, "a", wait(state, selector, 0)).await?["value"],
            json!({"condition":"element","state":state})
        );
    }
    for (selector, code) in [("#absent", "WAIT_TIMEOUT"), ("#?", "INVALID_WAIT_SELECTOR")] {
        assert_eq!(
            rt.execute(
                command("a", wait("visible", selector, 100)),
                choice(),
                Cancellation::default()
            )
            .await?["code"],
            code
        );
    }
    let select = |values: Value| json!({"action":"select","values":values,"target":entry(view,"Paint").unwrap(),"document_epoch":epoch});
    for values in [json!(["missing"]), json!(["Off"]), json!(["r", "Red"])] {
        let refused = rt
            .execute(
                command("a", select(values)),
                choice(),
                Cancellation::default(),
            )
            .await?;
        assert_eq!(refused["code"], "INVALID_SELECT_OPTION");
        assert_eq!(refused["input_sent"], false);
    }
    let result = call(rt, "a", select(json!(["Red", "b"]))).await?;
    assert_eq!(result["value"], json!(["r", "b"]));
    let updated = call(rt, "a", json!({"action":"read"})).await?;
    assert!(updated["text"].as_str().unwrap().contains("Paint r-b"));
    let next = call(
        rt,
        "a",
        json!({"action":"navigate","url":format!("{url}?another")}),
    )
    .await?;
    let mut current = next["state"]["document_epoch"].clone();
    assert_ne!(current, *epoch);
    assert_eq!(
        rt.execute(
            command("a", json!({"action":"back","document_epoch":epoch})),
            choice(),
            Cancellation::default()
        )
        .await?["code"],
        "STALE_ELEMENT_REFERENCE"
    );
    for action in ["back", "forward", "reload"] {
        let outcome = call(rt, "a", json!({"action":action,"document_epoch":current})).await?;
        assert_eq!(outcome["navigated"], true, "{outcome}");
        assert_ne!(current, outcome["state"]["document_epoch"]);
        current = outcome["state"]["document_epoch"].clone();
        assert_eq!(
            outcome["state"]["url"]
                .as_str()
                .unwrap()
                .ends_with("?another"),
            action != "back"
        );
    }
    assert_eq!(
        call(
            rt,
            "a",
            json!({"action":"forward","document_epoch":current})
        )
        .await?["navigated"],
        false
    );
    Ok(())
}

async fn work(rt: &BrowserRuntime, url: &str) -> Result<()> {
    let open = json!({"action":"new_page","url":url});
    let first = call(rt, "a", open.clone()).await?;
    assert_eq!(first["target"]["owner_chat_id"], "a");
    assert_eq!(first["target"]["title"], "Local Δ");
    assert_eq!(first["target"]["shown"], false);
    assert_eq!(rt.state("a", &choice()).await?["state"], "ready");
    let observe = json!({"action":"read"});
    let view = call(rt, "a", observe.clone()).await?;
    assert!(view["text"].as_str().unwrap().contains("Empty"));
    let epoch = &view["state"]["document_epoch"];
    let input = entry(&view, "Search")?;
    let fill = json!({"action":"fill","target":input,"document_epoch":epoch,"text":"Δέλτα 🐚"});
    call(rt, "a", fill.clone()).await?;
    call(
        rt,
        "a",
        json!({"action":"keys","target":input,"document_epoch":epoch,"keys":"Enter"}),
    )
    .await?;
    let bad = command(
        "a",
        json!({"action":"keys","target":input,"document_epoch":epoch,"keys":"Enter Enter"}),
    );
    assert_eq!(
        rt.execute(bad, choice(), Cancellation::default()).await?["code"],
        "UNSUPPORTED_BROWSER_KEY"
    );
    let current = call(rt, "a", observe.clone()).await?;
    assert!(current["text"]
        .as_str()
        .unwrap()
        .contains("Pressed Δέλτα 🐚"));
    assert_eq!(
        rt.execute(
            command("a", fill.clone()),
            choice(),
            Cancellation::default()
        )
        .await?["code"],
        "STALE_ELEMENT_REFERENCE"
    );
    let click = json!({"action":"click","target":entry(&current,"Apply")?,"document_epoch":epoch});
    call(rt, "a", click.clone()).await?;
    let saved = call(rt, "a", observe.clone()).await?;
    assert!(saved["text"].as_str().unwrap().contains("Saved Δέλτα 🐚"));
    controls(rt, url, &saved).await?;
    let shot = call(rt, "a", json!({"action":"screenshot"})).await?;
    assert_eq!(shot["media_type"], "image/png");
    assert!(shot["data_b64"].as_str().unwrap().starts_with("iVBOR"));
    assert!(shot["image_width"].as_u64().unwrap() > 1);
    call(rt, "a", json!({"action":"mark_page","mark":"handoff"})).await?;
    call(
        rt,
        "a",
        json!({"action":"new_page","tab_id":"url:temp","url":"about:blank"}),
    )
    .await?;
    let remaining = call(rt, "a", json!({"action":"cleanup_run"})).await?;
    assert_eq!(remaining["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["tabs"][0]["kept"], "handoff");
    let next = call(rt, "a", json!({"action":"navigate","url":url})).await?;
    assert_ne!(next["state"]["document_epoch"], *epoch);
    assert_eq!(
        rt.execute(command("a", click), choice(), Cancellation::default())
            .await?["code"],
        "STALE_ELEMENT_REFERENCE"
    );
    assert!(rt.recordings("b")?.is_empty());
    call(rt, "b", open.clone()).await?;
    let other = call(rt, "b", observe.clone()).await?;
    assert!(other["text"].as_str().unwrap().contains("Empty"));
    assert_eq!(
        rt.execute(command("b", fill), choice(), Cancellation::default())
            .await?["code"],
        "STALE_ELEMENT_REFERENCE"
    );
    rt.release("a").await?;
    let records = rt.recordings("a")?;
    ensure!(!records.is_empty(), "No recordings");
    for row in &records {
        assert_eq!(row["complete"], true);
        let bytes = std::fs::read(row["path"].as_str().unwrap())?;
        assert!(bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]));
        assert_eq!(row["bytes"], bytes.len());
    }
    assert_eq!(rt.state("a", &choice()).await?["state"], "idle");
    assert_eq!(rt.state("b", &choice()).await?["state"], "ready");
    call(rt, "a", open).await?;
    let restored = call(rt, "a", observe).await?;
    assert!(restored["text"]
        .as_str()
        .unwrap()
        .contains("Saved Δέλτα 🐚"));
    assert_ne!(restored["state"]["document_epoch"], *epoch);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium with ffmpeg"]
async fn managed_reads_filter_before_limiting_and_retire_large_observations() -> Result<()> {
    const MANY: &str = r#"<!doctype html><meta charset=utf-8><title>Controls</title>
        <p id=result>Waiting</p><div role=heading>Heading</div>
        <button hidden>Hidden</button><button style="opacity:0">Transparent</button>
        <span role=button style="display:block;width:0">Empty</span>
        <div inert><button>Inert</button></div><input type=hidden>
        <details><summary>Details</summary></details>
        <script>
        for (let i=1; i<=1100; i++) {
            const node=document.createElement('button');
            node.textContent='Row '+i;
            node.onclick=()=>document.getElementById('result').textContent='Clicked '+i;
            document.body.append(node);
        }
        </script>"#;
    let app = PathBuf::from(
        std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
            .context("Explicit local driver required")?,
    );
    let tmp = tempfile::tempdir()?;
    let rt = runtime(&app, tmp.path())?;
    let url = page(MANY).await?;
    let result = async {
        call(&rt, "a", json!({"action":"new_page","url":url})).await?;
        let mut prior = Value::Null;
        for limit in [257, 1000, 1000, 1000, 1000, 1000] {
            let view = call(&rt, "a", json!({"action":"read","max_elements":limit,"max_chars":7})).await?;
            assert_eq!(view["text"], "Waiting");
            let rows = view["elements"].as_array().context("Missing elements")?;
            assert_eq!(rows.len(), limit);
            assert_eq!(rows[0]["name"], "Details");
            assert_eq!(rows[0]["role"], "button");
            assert_eq!(rows[limit - 1]["name"], format!("Row {}", limit - 1));
            let target = &rows[limit - 1]["ref"];
            assert_ne!(target, &prior["target"]);
            prior = json!({"action":"click","target":target,"document_epoch":view["state"]["document_epoch"]});
        }
        call(&rt, "a", prior.clone()).await?;
        let empty = call(&rt, "a", json!({"action":"read","max_elements":0})).await?;
        assert!(empty["text"].as_str().unwrap().starts_with("Clicked 999"));
        assert_eq!(empty["elements"], json!([]));
        let stale = rt.execute(command("a", prior), choice(), Cancellation::default()).await?;
        assert_eq!(stale["code"], "STALE_ELEMENT_REFERENCE");
        Ok::<_, anyhow::Error>(())
    }.await;
    rt.shutdown().await?;
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium with ffmpeg"]
async fn managed_html_exports_only_opted_in_structure_and_rendered_ranges() -> Result<()> {
    const DOCUMENT: &str = r#"<!doctype html><meta charset=utf-8><title>Fixture</title>
        <main role="main"><h1>Fixtures 🌱</h1>
        <table data-secret="private"><tr><td colspan=2>First</td></tr></table>
        <a href="/private?token=private" onclick="alert('private')">Link</a>
        <p hidden>private-hidden</p><span style="opacity:0">private-hidden</span>
        <template>private-template</template><!-- private-comment -->
        <input type="hidden" value="private-hidden">
        <form><input type=password value="private-password"><textarea>private-value</textarea></form>
        <script>const privateVariable='private-script'</script></main>"#;
    let app = PathBuf::from(
        std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
            .context("Explicit local driver required")?,
    );
    let tmp = tempfile::tempdir()?;
    let rt = runtime(&app, tmp.path())?;
    let url = page(DOCUMENT).await?;
    let result = html_read(&rt, &url).await;
    rt.shutdown().await?;
    result
}

async fn html_read(rt: &BrowserRuntime, url: &str) -> Result<()> {
    call(rt, "a", json!({"action":"new_page","url":url})).await?;
    let plain = call(rt, "a", json!({"action":"read"})).await?;
    assert!(plain.get("html_structure").is_none());
    for limit in [8, 200000] {
        let view = call(
            rt,
            "a",
            json!({"action":"read","max_elements":0,
            "include_html":true,"max_chars":limit}),
        )
        .await?;
        assert_eq!(view["elements"], json!([]));
        let source = view["text"]
            .as_str()
            .unwrap()
            .encode_utf16()
            .collect::<Vec<_>>();
        let structure = &view["html_structure"];
        let rows = structure.as_array().context("Missing page structure")?;
        assert!(!structure.to_string().contains("private"));
        assert!(rows.contains(&json!(["main", "main", 1, 1])));
        assert!(rows.contains(&json!(["td", "", 2, 1])));
        let mut fragments = Vec::new();
        for parts in rows.iter().filter_map(Value::as_array) {
            if let [start, end] = parts.as_slice() {
                let start = start.as_u64().unwrap() as usize;
                let end = end.as_u64().unwrap() as usize;
                fragments.push(String::from_utf16(&source[start..end])?);
            }
        }
        let expected = if limit == 8 {
            vec!["Fixtures"]
        } else {
            vec!["Fixtures 🌱", "First", "Link"]
        };
        assert_eq!(fragments, expected);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium with ffmpeg"]
async fn managed_profiles_actions_and_recordings_are_chat_scoped() -> Result<()> {
    let app = PathBuf::from(
        std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
            .context("Explicit local driver required")?,
    );
    exercise(&app, false).await?;
    #[cfg(windows)]
    {
        let temp = tempfile::tempdir()?;
        let profile = temp.path().join("depth".repeat(22));
        let rt = runtime(&app, &profile)?;
        let result = rt
            .execute(
                command("a", json!({"action":"new_page","url":"about:blank"})),
                choice(),
                Cancellation::default(),
            )
            .await;
        rt.shutdown().await?;
        assert_eq!(result?["code"], "PROFILE_UNAVAILABLE");
        let active = profile.join("data/browser/profiles/chromium");
        let mut scopes = std::fs::read_dir(active)?;
        let scope = scopes
            .next()
            .context("Missing the bound Windows profile")??;
        assert!(scopes.next().is_none());
        assert!(!scope.path().join("Default").try_exists()?);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_APP with a relocated pinned driver"]
async fn relocated_installed_runtime_uses_only_explicit_app_and_writable_profile() -> Result<()> {
    let app = PathBuf::from(
        std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_APP")
            .context("Explicit relocated app required")?,
    );
    exercise(&app, true).await
}

async fn exercise(app: &Path, installed: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let rt = if installed {
        BrowserRuntime::open(app, temp.path(), true)?.loopback_only()
    } else {
        runtime(app, temp.path())?
    };
    ensure!(
        rt.available_catalog()["modes"]
            .as_array()
            .unwrap()
            .contains(&json!("managed")),
        "Missing local Chromium"
    );
    let url = page(HTML).await?;
    let result = work(&rt, &url).await;
    let close = rt.shutdown().await;
    result?;
    close
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium"]
async fn managed_downloads_stream_only_from_the_active_document() -> Result<()> {
    const BODY: &str = r#"<!doctype html><meta charset=UTF-8><title>Local</title>
        <a download="data.bin" id="file">Download</a>
        <script>
        const bytes=new Uint8Array(1240123).fill(49);
        file.href=URL.createObjectURL(new Blob([bytes]));
        </script>"#;
    let app = std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
        .context("Explicit Chromium fixture required")?;
    let dir = tempfile::tempdir()?;
    let rt = runtime(Path::new(&app), dir.path())?;
    let store = variant1_runtime::artifacts::ArtifactStore::open(dir.path().join("output"))?;
    let url = page(BODY).await?;
    let mut selection = choice();
    if cfg!(windows) {
        selection["click_timeout_s"] = selection["command_timeout_s"].clone();
    }
    let invoke = |body| {
        rt.execute_tool(
            command("chat", body),
            selection.clone(),
            json!({"chat_id":"chat"}),
            Cancellation::default(),
        )
    };
    let opened = invoke(json!({"action":"new_page","url":url})).await?;
    assert_eq!(opened.result["ok"], true);
    assert!(opened.downloads.is_empty());
    for attempt in 0..2 {
        let read = invoke(json!({"action":"read"})).await?;
        assert!(read.downloads.is_empty());
        let view = read.result;
        let reply = invoke(
            json!({"action":"click","document_epoch":view["state"]["document_epoch"],
            "target":entry(&view,"Download")?}),
        )
        .await?;
        assert_eq!(reply.result["ok"], true, "{}", reply.result);
        assert_eq!(reply.downloads.len(), 1);
        let file = reply.downloads.into_iter().next().unwrap();
        if attempt == 0 {
            assert!(file.publish(&store, "other", "url:work").is_err());
            continue;
        }
        let data = file.publish(&store, "chat", "url:work")?;
        assert_eq!(data["suggested_filename"], "data.bin");
        assert_eq!(data["bytes"], 1_240_123);
        assert_eq!(data["state"], "completed");
        let artifact = data["artifact_ref"].as_str().unwrap();
        assert_eq!(
            store.read_bytes_scoped(artifact, "chat")?,
            vec![49; 1_240_123]
        );
        assert!(store.read_bytes_scoped(artifact, "other").is_err());
    }
    rt.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium"]
async fn trace_only_seals_one_explicit_run_and_keeps_the_archive_private() -> Result<()> {
    use std::io::{Cursor, Read};
    use variant1_runtime::browser::TraceControl;

    let app = std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
        .context("Explicit Chromium fixture required")?;
    let dir = tempfile::tempdir()?;
    let rt = runtime(Path::new(&app), dir.path())?;
    let store = variant1_runtime::artifacts::ArtifactStore::open(dir.path().join("output"))?;
    let url = page(HTML).await?;
    let selection = json!({"mode":"managed","headed":false,"command_timeout_s":15});
    let id = "b".repeat(48);
    let start = |discard| TraceControl::Start {
        id: id.clone(),
        screenshots: true,
        snapshots: true,
        discard,
    };
    let stop = || TraceControl::Stop { id: id.clone() };
    let scope = || json!({"chat_id":"chat"});
    let invoke = |body| {
        rt.execute_tool(
            command("chat", body),
            selection.clone(),
            scope(),
            Cancellation::default(),
        )
    };
    let trace = |action| {
        rt.trace(
            "run",
            action,
            selection.clone(),
            scope(),
            Cancellation::default(),
        )
    };

    assert!(trace(start(Cancellation::default())).await.is_err());
    assert_eq!(rt.state("chat", &selection).await?["state"], "idle");
    for cancelled in [true, false] {
        let open = invoke(json!({"action":"new_page","url":url})).await?;
        assert_eq!(open.result["ok"], true);
        assert!(invoke(json!({"action":"trace_start"})).await.is_err());
        let discard = Cancellation::default();
        assert!(trace(start(discard.clone())).await?.is_none());
        assert!(trace(start(Cancellation::default())).await.is_err());
        assert!(rt
            .trace(
                "other",
                stop(),
                selection.clone(),
                scope(),
                Cancellation::default()
            )
            .await
            .is_err());
        assert!(trace(TraceControl::Stop { id: "c".repeat(48) })
            .await
            .is_err());
        let denied = rt
            .execute_scoped(
                json!({"action":"inspect_tabs", "owner_chat_id":"chat", "run_id":"run"}),
                selection.clone(),
                scope(),
                Cancellation::default(),
            )
            .await?;
        assert_eq!(denied["ok"], false);
        let view = invoke(json!({"action":"read"})).await?.result;
        let action = invoke(json!({"action":"fill","target":entry(&view,"Search")?,
            "text":"synthetic marker","document_epoch":view["state"]["document_epoch"]}))
        .await?;
        assert_eq!(action.result["ok"], true);
        assert!(action.trace.is_none());
        if cancelled {
            discard.cancel();
            assert!(trace(stop()).await.is_err());
            rt.release("chat").await?;
            continue;
        }
        let archive = trace(stop()).await?.context("no trace")?;
        assert!(trace(stop()).await.is_err());
        assert!(trace(start(Cancellation::default())).await.is_err());
        let reference = format!("artifact://sha256/{}", archive.digest());
        assert!(store.read_bytes_scoped(&reference, "chat").is_err());
        assert_eq!(archive.publish(&store, "chat", "run", &id)?, reference);
        assert!(store.read_bytes_scoped(&reference, "other").is_err());
        let mut zip =
            zip::ZipArchive::new(Cursor::new(store.read_bytes_scoped(&reference, "chat")?))?;
        let mut steps = String::new();
        zip.by_name("trace.trace")?.read_to_string(&mut steps)?;
        assert!(steps.contains("synthetic marker"));
        assert!(zip
            .file_names()
            .all(|key| !key.starts_with("resources/src@")));
    }
    rt.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local Chromium with ffmpeg"]
async fn viewport_preserves_login_notice_and_checks_document_before_resizing() -> Result<()> {
    let root = std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
        .context("Explicit local driver required")?;
    let tmp = tempfile::tempdir()?;
    let rt = runtime(Path::new(&root), tmp.path())?;
    let url = page(r#"<!doctype html><input type=password aria-label="Fixture">
        <div id="size"></div><script>
        function measure(){document.getElementById("size").textContent = innerWidth+" by "+innerHeight}
        addEventListener("resize",measure);measure()
        </script>"#).await?;
    let result = async {
        call(&rt, "a", json!({"action":"new_page","url":url})).await?;
        let read = call(&rt, "a", json!({"action":"read"})).await?;
        assert_eq!(rt.state("a", &choice()).await?["state"], "login_required");
        let epoch = &read["state"]["document_epoch"];
        let wait = json!({"action":"wait","condition":"element","timeout_ms":0,"state":"visible",
            "backend_ref":entry(&read, "Fixture")?,"document_epoch":epoch});
        assert_eq!(
            call(&rt, "a", wait.clone()).await?["value"]["state"],
            "visible"
        );
        let resize =
            json!({"action":"set_viewport","width":501,"height":311,"document_epoch":epoch});
        let resized = call(&rt, "a", resize).await?;
        assert_eq!(resized["state"]["document_epoch"], *epoch);
        let expired = rt
            .execute(command("a", wait), choice(), Cancellation::default())
            .await?;
        assert_eq!(expired["code"], "STALE_ELEMENT_REFERENCE");
        assert_eq!(rt.state("a", &choice()).await?["state"], "login_required");
        let after = call(&rt, "a", json!({"action":"reload","document_epoch":epoch})).await?;
        assert_ne!(after["state"]["document_epoch"], *epoch);
        let old = json!({"action":"set_viewport","mode":"auto","document_epoch":epoch});
        let denied = rt
            .execute(command("a", old), choice(), Cancellation::default())
            .await?;
        assert_eq!(denied["code"], "STALE_ELEMENT_REFERENCE");
        let current = call(&rt, "a", json!({"action":"read"})).await?;
        assert_eq!(current["state"]["viewport"], resized["state"]["viewport"]);
        assert!(current["text"].as_str().unwrap().contains("501 by 311"));
        Ok::<(), anyhow::Error>(())
    }
    .await;
    rt.shutdown().await?;
    result
}
