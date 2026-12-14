use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use variant1_runtime::{bridge::Cancellation, browser::BrowserRuntime};

const ROOT: &str = "url:root";
const OWNER: &str = "synthetic-owner";

async fn serve(mut stream: TcpStream) -> Result<()> {
    let mut buffer = [0; 8192];
    let mut len = 0;
    while !buffer[..len].windows(4).any(|part| part == b"\r\n\r\n") {
        let n = stream.read(&mut buffer[len..]).await?;
        ensure!(n > 0);
        len += n;
    }
    let page = match std::str::from_utf8(&buffer[..len])?
        .split_whitespace()
        .nth(1)
    {
        Some("/root") => {
            r#"<title>Root</title><button onclick="window.open('/child')">Open child</button>"#
        }
        Some("/child") => {
            r#"<title>Child</title><button onclick="window.open('/nested')">Open nested</button>"#
        }
        Some("/nested") => "<title>Nested</title><p>Nested fixture</p>",
        _ => "",
    };
    let body = format!("<!doctype html>{page}");
    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

async fn site() -> Result<(String, JoinSet<()>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/root", listener.local_addr()?);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut clients = JoinSet::new();
        while let Ok((stream, peer)) = listener.accept().await {
            while clients.try_join_next().is_some() {}
            if peer.ip().is_loopback() && clients.len() < 16 {
                clients.spawn(async move {
                    let _ = timeout(Duration::from_secs(3), serve(stream)).await;
                });
            }
        }
    });
    Ok((url, tasks))
}

fn selection() -> Value {
    json!({"mode":"managed","headed":false,"evaluate_enabled":false})
}

fn scope() -> Value {
    json!({"chat_id":OWNER,"conversation_id":"conversation","workspace_id":"workspace"})
}

fn command(run: &str, mut cmd: Value) -> Value {
    cmd["owner_chat_id"] = OWNER.into();
    cmd["run_id"] = run.into();
    cmd
}

async fn call(rt: &BrowserRuntime, run: &str, cmd: Value) -> Result<Value> {
    let mut current = scope();
    current["kernel_generation"] = if run == "first" { 1.into() } else { 2.into() };
    let reply = rt
        .execute_scoped(
            command(run, cmd),
            selection(),
            current,
            Cancellation::default(),
        )
        .await?;
    ensure!(reply["ok"] == true, "Managed operation failed");
    Ok(reply)
}

async fn popup(rt: &BrowserRuntime, id: &str, button: &str, path: &str) -> Result<String> {
    let view = call(rt, "first", json!({"action":"read","tab_id":id})).await?;
    let target = view["elements"]
        .as_array()
        .context("Missing elements")?
        .iter()
        .find(|row| row["name"] == button)
        .context("Missing button")?;
    call(
        rt,
        "first",
        json!({"action":"click","tab_id":id,"target":target["ref"],
        "document_epoch":view["state"]["document_epoch"]}),
    )
    .await?;
    timeout(Duration::from_secs(6), async {
        loop {
            let tabs = call(rt, "first", json!({"action":"tabs"})).await?;
            let rows = tabs["tabs"].as_array().context("No tabs")?;
            ensure!(rows
                .iter()
                .any(|row| row["active"] == true && row["tab_id"] == ROOT));
            if let Some(row) = rows
                .iter()
                .find(|r| r["url"].as_str().is_some_and(|url| url.ends_with(path)))
            {
                ensure!(
                    row["owner_chat_id"] == OWNER
                        && row["active"] == false
                        && row["shown"] == false
                );
                ensure!(row["opened_by"] == "popup" && row["opened_run_id"] == "");
                let id = row["tab_id"].as_str().context("Missing popup ID")?;
                ensure!(id.starts_with("popup:") && id.len() == 38);
                return Ok(id.to_owned());
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?
}

async fn exercise(rt: &BrowserRuntime, url: &str) -> Result<()> {
    let open = json!({"action":"new_page","tab_id":ROOT,"url":url});
    call(rt, "first", open.clone()).await?;
    let child = popup(rt, ROOT, "Open child", "/child").await?;
    let nested = popup(rt, &child, "Open nested", "/nested").await?;
    ensure!(child != nested);
    call(
        rt,
        "first",
        json!({"action":"new_page","tab_id":"url:unused","url":"about:blank"}),
    )
    .await?;
    let cleanup = command("first", json!({"action":"cleanup_run"}));
    let ack = rt
        .execute(cleanup.clone(), selection(), Cancellation::default())
        .await?;
    assert_eq!(ack["code"], "PROFILE_SCOPE_CHANGED");
    assert!(ack.get("tabs").is_none());
    let retained = call(rt, "second", json!({"action":"tabs"})).await?;
    assert_eq!(retained["tabs"].as_array().unwrap().len(), 4);
    call(rt, "first", json!({"action":"cleanup_run"})).await?;
    let continued = call(rt, "second", json!({"action":"tabs"})).await?;
    let rows = continued["tabs"].as_array().context("Missing tabs")?;
    assert_eq!(rows.len(), 3);
    for id in [ROOT, &child, &nested] {
        assert!(rows.iter().any(|r| r["tab_id"] == id));
    }
    let read = command("second", json!({"action":"read","tab_id":nested}));
    for key in [
        "branch_id",
        "workspace_revision",
        "worktree_id",
        "workspace_id",
        "conversation_id",
    ] {
        let mut changed = scope();
        changed[key] = if key == "workspace_revision" {
            1.into()
        } else {
            "new".into()
        };
        for cmd in [read.clone(), cleanup.clone()] {
            let denied = rt
                .execute_scoped(cmd, selection(), changed.clone(), Cancellation::default())
                .await?;
            assert_eq!(denied["code"], "PROFILE_SCOPE_CHANGED");
            assert!(!denied.to_string().contains(&nested));
        }
    }
    let mut other = read.clone();
    other["owner_chat_id"] = "other".into();
    assert!(rt
        .execute(other, selection(), Cancellation::default())
        .await
        .is_err());
    let mut changed = selection();
    changed["dialog_policy"] = "auto_accept".into();
    assert!(rt
        .execute_scoped(
            read.clone(),
            changed.clone(),
            scope(),
            Cancellation::default()
        )
        .await
        .is_err());
    call(rt, "second", json!({"action":"close_page","tab_id":child})).await?;
    let view = call(rt, "second", json!({"action":"read","tab_id":nested})).await?;
    assert_eq!(view["state"]["title"], "Nested");
    assert!(view["text"].as_str().unwrap().contains("Nested fixture"));
    let stale = command("second", json!({"action":"read","tab_id":child}));
    let reply = rt
        .execute_scoped(stale, selection(), scope(), Cancellation::default())
        .await?;
    assert_eq!(reply["code"], "STALE_ELEMENT_REFERENCE");
    rt.release(OWNER).await?;
    let fresh = rt
        .execute_scoped(
            command("new", open),
            changed.clone(),
            scope(),
            Cancellation::default(),
        )
        .await?;
    assert_eq!(fresh["ok"], true);
    let denied = rt
        .execute_scoped(read, changed.clone(), scope(), Cancellation::default())
        .await?;
    assert_eq!(denied["code"], "STALE_ELEMENT_REFERENCE");
    let inventory = rt
        .execute_scoped(
            command("new", json!({"action":"tabs"})),
            changed,
            scope(),
            Cancellation::default(),
        )
        .await?;
    assert_eq!(inventory["tabs"].as_array().unwrap().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_caller_cannot_reissue_a_popup_identifier_as_a_new_page() -> Result<()> {
    let root = tempfile::tempdir()?;
    let runtime =
        BrowserRuntime::open(&root.path().join("app"), &root.path().join("profile"), true)?
            .loopback_only();
    let stale = format!("popup:{}", "a".repeat(32));
    let forged = command(
        "later",
        json!({"action":"new_page","tab_id":stale,"url":"about:blank"}),
    );
    let mistaken = runtime
        .execute_scoped(forged, selection(), scope(), Cancellation::default())
        .await;
    assert!(mistaken.is_err());
    assert_eq!(runtime.state(OWNER, &selection()).await?["state"], "idle");
    assert_eq!(
        call(&runtime, "later", json!({"action":"tabs"})).await?["tabs"],
        json!([])
    );
    runtime.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires VARIANT1_TEST_PLAYWRIGHT_ROOT pointing to this checkout and pinned headless Chromium"]
async fn managed_turns_keep_scoped_pages_and_opener_descendants_only() -> Result<()> {
    let root = PathBuf::from(
        env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").context("Explicit local fixture required")?,
    );
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    ensure!(root.is_absolute() && root.canonicalize()? == checkout);
    for key in [
        "VARIANT1_BROWSER_FABRIC_DB",
        "VARIANT1_BROWSER_PROFILE_ROOT",
    ] {
        ensure!(env::var_os(key).is_none());
    }
    let profile = tempfile::tempdir()?;
    let runtime = BrowserRuntime::open(&root, profile.path(), false)?.loopback_only();
    let (url, mut tasks) = site().await?;
    let result = timeout(Duration::from_secs(60), exercise(&runtime, &url)).await;
    let shutdown = timeout(Duration::from_secs(20), runtime.shutdown()).await;
    tasks.shutdown().await;
    result??;
    shutdown??;
    profile.close()?;
    Ok(())
}
