use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use variant1_runtime::{bridge::Cancellation, browser::BrowserRuntime};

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

async fn page() -> Result<String> {
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/page", server.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                if stream.read(&mut request).await.is_ok() {
                    let payload=format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",HTML.len(),HTML);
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
async fn managed_profiles_actions_and_recordings_are_chat_scoped() -> Result<()> {
    let app = PathBuf::from(
        std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
            .context("Explicit local driver required")?,
    );
    exercise(&app, false).await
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
    let url = page().await?;
    let result = work(&rt, &url).await;
    let close = rt.shutdown().await;
    result?;
    close
}
