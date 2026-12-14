use anyhow::{ensure, Context, Result};
use reqwest::{redirect::Policy, Client};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};
use variant1_runtime::{
    artifacts::files::Directory, bridge::Cancellation, browser::BrowserRuntime,
};

const LIMIT: Duration = Duration::from_secs(25);
const TICK: Duration = Duration::from_millis(30);
const SENTINEL: &str = "original-private-tab";
const OWNED: &str = "session-created-tab";
const POPUP: &str = "unassigned-external-popup";

async fn respond(mut socket: TcpStream) -> Result<()> {
    let mut buf = [0; 8192];
    let mut n = 0;
    while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
        let count = socket.read(&mut buf[n..]).await?;
        ensure!(count != 0);
        n += count;
    }
    let headers = std::str::from_utf8(&buf[..n])?;
    let shared = headers
        .lines()
        .any(|line| line.eq_ignore_ascii_case("cookie: v1_context=fixture"));
    let (title, cookie) = match headers.split_whitespace().nth(1) {
        Some("/sentinel") => (
            SENTINEL,
            "Set-Cookie: v1_context=fixture; Path=/; HttpOnly; SameSite=Lax\r\n",
        ),
        Some("/owned") if shared => (OWNED, ""),
        Some("/popup") => (POPUP, ""),
        _ => ("new-or-wrong-context", ""),
    };
    let dialog = if title == OWNED {
        r#"<script>
        if (!confirm("Test page only")) document.title = "dialog-dismissed";
        let child;
        </script>
        <button onclick="child=window.open('/popup')">Open</button>
        <button onclick="child.close()">Close</button>"#
    } else {
        ""
    };
    let html = format!("<!doctype html><title>{title}</title>{dialog}<main>{title}</main>");
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nCache-Control: no-store\r\n{cookie}Content-Length: {}\r\n\r\n{html}",html.len());
    socket.write_all(reply.as_bytes()).await?;
    Ok(())
}

async fn site() -> Result<(String, JoinSet<()>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut clients = JoinSet::new();
        while let Ok((socket, peer)) = listener.accept().await {
            while clients.try_join_next().is_some() {}
            if peer.ip().is_loopback() && clients.len() < 16 {
                clients.spawn(async move {
                    let _ = timeout(Duration::from_secs(3), respond(socket)).await;
                });
            }
        }
    });
    Ok((origin, tasks))
}

fn headless(root: &Path) -> Result<PathBuf> {
    let relative = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "chrome-headless-shell-mac-arm64/chrome-headless-shell",
        ("macos", "x86_64") => "chrome-headless-shell-mac-x64/chrome-headless-shell",
        ("linux", "x86_64") => "chrome-headless-shell-linux64/chrome-headless-shell",
        ("linux", "aarch64") => "chrome-linux/headless_shell",
        ("windows", _) => "chrome-headless-shell-win64/chrome-headless-shell.exe",
        _ => anyhow::bail!("Unsupported pinned headless browser platform"),
    };
    let dir = Directory::open(
        &root.join("backend/.playwright-browsers/chromium_headless_shell-1228"),
        false,
    )?;
    dir.read("INSTALLATION_COMPLETE")?;
    let path = dir.path.join(relative);
    let file = Directory::open(path.parent().unwrap(), false)?.read(path.file_name().unwrap())?;
    let meta = file.metadata()?;
    ensure!(meta.len() > 4096);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1 && meta.mode() & 0o111 != 0);
    }
    Ok(path)
}

fn chromium(root: &Path, directory: &Path, page: &str) -> Result<Process> {
    let cwd = directory
        .to_str()
        .context("Missing test directory")?
        .to_owned();
    let mut env = BTreeMap::new();
    for name in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TEMP",
        "TMP",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
    ] {
        env.insert(name.to_owned(), cwd.clone());
    }
    #[cfg(unix)]
    env.insert("PATH".into(), "/usr/bin:/bin".into());
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut bytes = vec![0u16; 32768];
        let n = unsafe { GetSystemDirectoryW(bytes.as_mut_ptr(), bytes.len() as u32) } as usize;
        ensure!(n > 0 && n < bytes.len());
        let system = PathBuf::from(String::from_utf16(&bytes[..n])?);
        let windows = system.parent().context("Missing Windows directory")?;
        env.insert("SystemRoot".into(), windows.to_string_lossy().into_owned());
        env.insert("WINDIR".into(), windows.to_string_lossy().into_owned());
        env.insert("PATH".into(), system.to_string_lossy().into_owned());
    }
    let mut argv = vec![
        headless(root)?
            .to_str()
            .context("Missing test executable")?
            .to_owned(),
        format!("--user-data-dir={}", directory.join("synthetic").display()),
    ];
    argv.extend(
        [
            "--headless",
            "--remote-debugging-port=0",
            "--remote-debugging-address=127.0.0.1",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-default-apps",
            "--no-default-browser-check",
            "--no-first-run",
            "--disable-gpu",
            "--disable-breakpad",
            "--disable-crash-reporter",
            "--disable-extensions",
            "--no-proxy-server",
            "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
            "--password-store=basic",
            "--use-mock-keychain",
            page,
        ]
        .map(str::to_owned),
    );
    let process = Process::spawn(SpawnSpec {
        argv,
        cwd,
        env,
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    })?;
    process.close_input()?;
    Ok(process)
}

async fn endpoint(chrome: &Process) -> Result<u16> {
    let mut logged = Vec::new();
    loop {
        ensure!(
            chrome.try_wait()?.is_none(),
            "Headless fixture exited before CDP startup"
        );
        let mut bytes = [0; 4096];
        match chrome.read(Stream::Stderr, &mut bytes) {
            Ok(n) => logged.extend_from_slice(&bytes[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => (),
            Err(e) => return Err(e.into()),
        }
        ensure!(logged.len() <= 65536, "Unexpected browser startup output");
        let line = String::from_utf8_lossy(&logged);
        if let Some((_, value)) = line.split_once("DevTools listening on ws://127.0.0.1:") {
            if let Some((port, _)) = value.split_once("/devtools/browser/") {
                let port = port.parse::<u16>()?;
                ensure!(port > 0);
                return Ok(port);
            }
        }
        sleep(TICK).await;
    }
}

async fn targets(client: &Client, port: u16, with_owned: bool) -> Result<String> {
    inventory(client, port, with_owned, false).await
}

async fn inventory(
    client: &Client,
    port: u16,
    with_owned: bool,
    with_popup: bool,
) -> Result<String> {
    loop {
        let response = client
            .get(format!("http://127.0.0.1:{port}/json/list"))
            .send()
            .await
            .ok()
            .context("Headless browser stopped serving CDP")?;
        ensure!(response.status().is_success());
        let bytes = response
            .bytes()
            .await
            .ok()
            .context("CDP response was incomplete")?;
        let rows: Vec<Value> = serde_json::from_slice(&bytes)?;
        let pages: Vec<_> = rows.iter().filter(|r| r["type"] == "page").collect();
        if pages.len() == 1 + usize::from(with_owned) + usize::from(with_popup)
            && (!with_owned || pages.iter().any(|r| r["title"] == OWNED))
            && (!with_popup || pages.iter().any(|r| r["title"] == POPUP))
        {
            if let Some(id) = pages
                .iter()
                .find(|r| r["title"] == SENTINEL)
                .and_then(|row| row["id"].as_str())
            {
                return Ok(id.to_owned());
            }
        }
        sleep(TICK).await;
    }
}

async fn call(
    runtime: &BrowserRuntime,
    chat: &str,
    options: &Value,
    mut command: Value,
) -> Result<Value> {
    command["owner_chat_id"] = chat.into();
    command["run_id"] = "synthetic-run".into();
    timeout(
        LIMIT,
        runtime.execute(command, options.clone(), Cancellation::default()),
    )
    .await?
}

async fn click(runtime: &BrowserRuntime, selection: &Value, name: &str) -> Result<()> {
    let read = call(
        runtime,
        "first",
        selection,
        json!({"action":"read","tab_id":"url:fixture"}),
    )
    .await?;
    let button = read["elements"]
        .as_array()
        .context("Missing elements")?
        .iter()
        .find(|row| row["name"] == name)
        .context("Missing fixture button")?;
    let reply = call(
        runtime,
        "first",
        selection,
        json!({"action":"click","tab_id":"url:fixture",
        "target":button["ref"],"document_epoch":read["state"]["document_epoch"]}),
    )
    .await?;
    ensure!(reply["ok"] == true, "Fixture button could not be activated");
    Ok(())
}

fn private(value: &str, port: u16) -> Result<()> {
    ensure!(
        ![
            "127.0.0.1:",
            "localhost:",
            "/devtools/browser/",
            "private-value",
            "private-endpoint",
            SENTINEL
        ]
        .iter()
        .any(|s| value.contains(s))
            && !value.contains(&format!(":{port}")),
        "Browser error exposed endpoint or caller data"
    );
    Ok(())
}

async fn exercise(runtime: &BrowserRuntime, chrome: &Process, origin: &str) -> Result<()> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    let port = timeout(LIMIT, endpoint(chrome)).await??;
    let original = timeout(LIMIT, targets(&client, port, false)).await??;
    let selection = json!({"mode":"cdp","cdp_url":format!("http://127.0.0.1:{port}"),
        "dialog_policy":"auto_accept"});
    let open = json!({"action":"new_page","tab_id":"url:fixture","url":format!("{origin}/owned")});
    let invalid =
        json!({"mode":"cdp","cdp_url":format!("http://user:private-value@127.0.0.1:{port}")});
    let err = call(runtime, "invalid", &invalid, open.clone())
        .await
        .err()
        .context("Credential-bearing CDP URL accepted")?;
    private(&format!("{err:#}"), port)?;
    let missing = json!({"mode":"cdp","cdp_url":format!("{origin}/private-endpoint")});
    let res = call(runtime, "missing", &missing, open.clone()).await?;
    private(&res.to_string(), port)?;
    ensure!(
        res["ok"] == false && res["code"] == "CONNECTION_FAILED",
        "Invalid discovery was accepted"
    );
    runtime.release("missing").await?;

    let opened = call(runtime, "first", &selection, open.clone()).await?;
    ensure!(
        opened["ok"] == true,
        "Failed to attach through the CDP discovery endpoint"
    );
    ensure!(
        opened["target"]["title"] == OWNED,
        "Owned page did not keep its context and dialog policy"
    );
    ensure!(
        timeout(LIMIT, targets(&client, port, true)).await?? == original,
        "External target changed"
    );
    let foreign = call(
        runtime,
        "first",
        &selection,
        json!({"action":"read","tab_id":original}),
    )
    .await?;
    ensure!(foreign["ok"] == false, "External target was readable");
    private(&foreign.to_string(), port)?;
    let alias = json!({"mode":"cdp","cdp_url":format!("http://localhost:{port}")});
    let blocked = call(runtime, "second", &alias, open.clone()).await?;
    private(&blocked.to_string(), port)?;
    ensure!(
        blocked["ok"] == false && blocked["code"] == "PROFILE_UNAVAILABLE",
        "Alias bypassed the endpoint lease"
    );
    runtime.release("second").await?;
    click(runtime, &selection, "Open").await?;
    ensure!(
        timeout(LIMIT, inventory(&client, port, true, true)).await?? == original,
        "Synthetic popup did not open"
    );
    let source = call(
        runtime,
        "first",
        &selection,
        json!({"action":"read","tab_id":"url:fixture"}),
    )
    .await?;
    ensure!(source["ok"] == true);
    let tabs = call(runtime, "first", &selection, json!({"action":"tabs"})).await?;
    let rows = tabs["tabs"]
        .as_array()
        .context("Missing session inventory")?;
    ensure!(
        rows.len() == 1
            && rows[0]["owner_chat_id"] == "first"
            && rows[0]["tab_id"] == "url:fixture"
            && rows[0]["storage_scope"] == "attached"
            && rows[0]["url"] == open["url"]
            && !tabs.to_string().contains(SENTINEL)
            && !tabs.to_string().contains("/sentinel")
            && !tabs.to_string().contains(POPUP)
            && !tabs.to_string().contains("/popup"),
        "Runtime included an external tab"
    );
    click(runtime, &selection, "Close").await?;
    ensure!(
        timeout(LIMIT, targets(&client, port, true)).await?? == original,
        "External popup was not closed by its opener"
    );
    runtime.release("first").await?;
    ensure!(
        chrome.try_wait()?.is_none()
            && timeout(LIMIT, targets(&client, port, false)).await?? == original,
        "Detach changed the existing browser or failed to remove an owned page"
    );
    let reopened = call(runtime, "second", &selection, open.clone()).await?;
    ensure!(reopened["ok"] == true, "Released endpoint remained locked");
    ensure!(
        timeout(LIMIT, targets(&client, port, true)).await?? == original,
        "Reattach changed the original target"
    );
    let cleaned = call(
        runtime,
        "second",
        &selection,
        json!({"action":"cleanup_run"}),
    )
    .await?;
    ensure!(
        cleaned["tabs"] == json!([])
            && timeout(LIMIT, targets(&client, port, false)).await?? == original,
        "CDP run cleanup unexpectedly retained a temporary tab"
    );
    let restart = call(runtime, "second", &selection, open).await?;
    ensure!(restart["ok"] == true);
    runtime.shutdown().await?;
    ensure!(
        chrome.try_wait()?.is_none()
            && timeout(LIMIT, targets(&client, port, false)).await?? == original,
        "Shutdown changed the existing browser or failed to remove an owned page"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires VARIANT1_TEST_PLAYWRIGHT_ROOT pointing to this checkout and pinned headless Chromium"]
async fn cdp_attaches_to_the_default_context_and_releases_only_owned_tabs() -> Result<()> {
    let Some(root) = env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").map(PathBuf::from) else {
        return Ok(());
    };
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    ensure!(
        root.is_absolute() && root.canonicalize()? == checkout,
        "Expected the current checkout"
    );
    for key in [
        "VARIANT1_BROWSER_FABRIC_DB",
        "VARIANT1_BROWSER_PROFILE_ROOT",
    ] {
        ensure!(
            env::var_os(key).is_none(),
            "Browser overrides must be unset for this fixture"
        );
    }
    let profile = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let runtime = BrowserRuntime::open(&root, profile.path(), false)?.loopback_only();
    let (origin, mut server) = site().await?;
    let chrome = chromium(&root, home.path(), &format!("{origin}/sentinel"))?;
    let result = timeout(
        Duration::from_secs(90),
        exercise(&runtime, &chrome, &origin),
    )
    .await;
    let shutdown = timeout(LIMIT, runtime.shutdown()).await;
    chrome.terminate(true)?;
    timeout(LIMIT, async {
        while chrome.try_wait()?.is_none() || chrome.active_process_count()? != 0 {
            sleep(TICK).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    drop(chrome);
    server.shutdown().await;
    home.close()?;
    profile.close()?;
    result??;
    shutdown??;
    Ok(())
}
