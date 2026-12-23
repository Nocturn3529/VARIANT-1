use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{self, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    sync::Notify,
    time::timeout,
};
use variant1_runtime::{bridge::Cancellation, browser::BrowserRuntime, identity::birth};

const ROOT: &str = "VARIANT1_TEST_PLAYWRIGHT_ROOT";
const OWNER: &str = "VARIANT1_TEST_BROWSER_OWNER";
const SNAPSHOT: &str = "descendants.json";
const ABRUPT_EXIT: i32 = 42;
const CLOSE: Duration = Duration::from_secs(20);

async fn site() -> Result<(String, Arc<Notify>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let arrived = Arc::new(Notify::new());
    let signal = arrived.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let signal = signal.clone();
            tokio::spawn(async move {
                let mut input = BufReader::new(stream.take(16384));
                let mut line = String::new();
                input.read_line(&mut line).await?;
                let hang = line.starts_with("GET /hang ");
                loop {
                    line.clear();
                    if input.read_line(&mut line).await? == 0 {
                        return Ok::<_, io::Error>(());
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut socket = input.into_inner().into_inner();
                if hang {
                    signal.notify_one();
                    tokio::io::copy(&mut socket, &mut tokio::io::sink()).await?;
                } else {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\r\n<title>Local</title>Recording").await?;
                }
                Ok(())
            });
        }
    });
    Ok((origin, arrived))
}

// Observe only descendants of this fixture's own driver. Chromium and ffmpeg
// may have their own sessions, so a count of the launcher's group is insufficient.
const OBSERVE: &str = r#"
import json, os, psutil, sys, time

def kind(name):
    if 'ffmpeg' in name:
        return 'recorder'
    if 'chrome' in name or 'headless' in name or 'chromium' in name:
        return 'browser'
    return 'helper'

def is_node(proc):
    if proc.name().lower() in ('node', 'node.exe'):
        return True
    try:
        exe = proc.exe()
        return bool(exe) and os.path.basename(exe).lower() in ('node', 'node.exe')
    except (psutil.Error, OSError):
        return False

owner = psutil.Process(int(sys.argv[1]))
deadline = time.monotonic() + 5
while True:
    rows = []
    for driver in owner.children():
        try:
            if not is_node(driver):
                continue
            for p in [driver] + driver.children(recursive=True):
                try:
                    role = 'driver' if p == driver else kind(p.name().lower())
                    if p.is_running() and p.status() != psutil.STATUS_ZOMBIE:
                        rows.append([p.pid, role, p.create_time()])
                except psutil.NoSuchProcess:
                    pass
        except psutil.NoSuchProcess:
            pass
    if {'driver', 'browser', 'recorder'} <= {row[1] for row in rows} or time.monotonic() >= deadline:
        print(json.dumps(rows))
        break
    time.sleep(0.05)
"#;

#[derive(Serialize, Deserialize)]
struct Descendant {
    pid: u32,
    role: String,
    started: u64,
}

async fn observe(root: &Path) -> Result<Vec<Descendant>> {
    let python = root.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    });
    let output = Command::new(python)
        .args(["-I", "-B", "-c", OBSERVE])
        .arg(process::id().to_string())
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(output.status.success(), "Process observation failed");
    let rows: Vec<(u32, String, f64)> = serde_json::from_slice(&output.stdout)?;
    let mut observed = Vec::new();
    for (pid, role, observed_start) in rows {
        let started = match birth(pid) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if (started - observed_start).abs() < 0.005 {
            observed.push(Descendant {
                pid,
                role,
                started: started.to_bits(),
            });
        }
    }
    for role in ["driver", "browser", "recorder"] {
        ensure!(observed.iter().any(|p| p.role == role), "No live {role}");
    }
    Ok(observed)
}

fn verify_exit(observed: &[Descendant], wait: Duration) -> Result<()> {
    let until = Instant::now() + wait;
    for child in observed {
        loop {
            match birth(child.pid) {
                Ok(time) if time.to_bits() != child.started => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
                _ if Instant::now() >= until => bail!("A {} survived cleanup", child.role),
                _ => std::thread::sleep(Duration::from_millis(40)),
            }
        }
    }
    Ok(())
}

fn request(action: &str, url: String) -> Value {
    json!({"owner_chat_id":"chat","run_id":"run","tab_id":"tab","action":action,"url":url})
}

async fn exercise(root: &Path, runtime: &BrowserRuntime, mode: &str) -> Result<Vec<Descendant>> {
    let (origin, hanging) = site().await?;
    let choice = json!({"mode":"managed","headed":false,"record_sessions":true,
        "navigation_timeout_s":60,"command_timeout_s":20});
    let opened = runtime
        .execute(
            request("new_page", format!("{origin}/ready")),
            choice.clone(),
            Cancellation::default(),
        )
        .await?;
    ensure!(
        opened["ok"] == true
            && opened["target"]["title"] == "Local"
            && opened["target"]["shown"] == false,
        "Headless launch failed ({})",
        opened["code"]
    );
    let cancel = Cancellation::default();
    let mut pending = Box::pin(runtime.execute(
        request("navigate", format!("{origin}/hang")),
        choice,
        cancel.clone(),
    ));
    if matches!(mode, "cancel" | "abrupt") {
        tokio::select! {
            _ = &mut pending => bail!("Navigation completed before retirement"),
            arrived = timeout(Duration::from_secs(10),hanging.notified()) => arrived?,
        }
    }
    let observed = observe(root).await?;
    let snapshot = fs::File::create_new(SNAPSHOT)?;
    serde_json::to_writer(&snapshot, &observed)?;
    snapshot.sync_all()?;
    match mode {
        "abrupt" => process::exit(ABRUPT_EXIT),
        "cancel" => {
            cancel.cancel();
            let result = timeout(Duration::from_secs(5), pending).await??;
            ensure!(
                result["ok"] == false && result["code"] == "UNCONFIRMED",
                "Missing cancellation outcome"
            );
            timeout(CLOSE, runtime.release("chat")).await??;
        }
        "shutdown" => (),
        _ => bail!("Invalid shutdown fixture"),
    }
    Ok(observed)
}

async fn owner(root: &Path, mode: &str) -> Result<()> {
    ensure!(fs::read_to_string("fixture")? == mode);
    for key in [
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
    ] {
        ensure!(env::var_os(key).is_none());
    }
    let profile = env::current_dir()?.join("profile");
    fs::create_dir(&profile)?;
    let runtime = BrowserRuntime::open(root, &profile, false)?.loopback_only();
    let result = timeout(Duration::from_secs(60), exercise(root, &runtime, mode)).await;
    let closed = timeout(CLOSE, runtime.shutdown()).await;
    let observed = result??;
    closed??;
    verify_exit(&observed, Duration::from_secs(2))
}

async fn run(root: &Path, mode: &str) -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join("fixture"), mode)?;
    let mut process = Command::new(env::current_exe()?);
    process
        .args([
            "--ignored",
            "--exact",
            "managed_browser_shutdown",
            "--test-threads=1",
            "--nocapture",
        ])
        .env_clear()
        .env(ROOT, root)
        .env(OWNER, mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .current_dir(temp.path());
    for name in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        process.env(name, temp.path());
    }
    #[cfg(windows)]
    for name in ["SystemRoot", "WINDIR"] {
        process.env(name, env::var_os(name).context("Missing system directory")?);
    }
    let status = timeout(Duration::from_secs(90), process.kill_on_drop(true).status()).await??;
    let path = temp.path().join(SNAPSHOT);
    if path.exists() {
        let observed: Vec<Descendant> = serde_json::from_slice(&fs::read(&path)?)?;
        verify_exit(&observed, Duration::from_secs(35))?;
    }
    let expected = if mode == "abrupt" { ABRUPT_EXIT } else { 0 };
    ensure!(
        status.code() == Some(expected) && path.is_file(),
        "Owner did not complete"
    );
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match fs::remove_dir_all(temp.path()) {
                Ok(()) => break,
                Err(e)
                    if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        let _ = temp.keep();
    }
    #[cfg(not(windows))]
    temp.close()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT at this checkout, pinned Chromium, ffmpeg and the source venv"]
async fn managed_browser_shutdown() -> Result<()> {
    let Some(root) = env::var_os(ROOT).map(PathBuf::from) else {
        return Ok(());
    };
    ensure!(
        root.is_absolute()
            && root.canonicalize()?
                == Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .canonicalize()?
    );
    if let Ok(mode) = env::var(OWNER) {
        return owner(&root, &mode).await;
    }
    for mode in ["shutdown", "cancel", "abrupt"] {
        run(&root, mode)
            .await
            .with_context(|| format!("Browser {mode} fixture failed"))?;
    }
    Ok(())
}
