use super::*;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::task::JoinSet;

#[derive(Default)]
struct Requests {
    clicks: AtomicUsize,
    downloads: AtomicUsize,
    prefixes: AtomicUsize,
}

impl Requests {
    async fn serve(&self, mut stream: TcpStream) -> Result<()> {
        let mut request = [0; 4096];
        let mut n = 0;
        while n < request.len() && !request[..n].contains(&b'\n') {
            let read = stream.read(&mut request[n..]).await?;
            if read == 0 {
                return Ok(());
            }
            n += read;
        }
        let line = &request[..n];
        if line.starts_with(b"GET /page ") {
            let html = r#"<!doctype html><title>Local</title>
                <a href="/data" download="data.bin" onclick="navigator.sendBeacon('/click','once')">Download</a>"#;
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len()).as_bytes()).await?;
        } else if line.starts_with(b"GET /data ") {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=data.bin\r\nContent-Length: 131072\r\nConnection: close\r\n\r\n").await?;
            // Send enough to start a real Chromium attachment before delaying the remaining bytes.
            let mut bytes = vec![b'a'; 65536];
            stream.write_all(&bytes).await?;
            stream.flush().await?;
            self.prefixes.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(7)).await;
            bytes.fill(b'b');
            stream.write_all(&bytes).await?;
        } else {
            if line.starts_with(b"POST /click ") {
                self.clicks.fetch_add(1, Ordering::SeqCst);
            }
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await?;
        }
        Ok(())
    }
}

enum Layout {
    Source,
    Installed,
}

async fn delayed_download(layout: Layout, long_budget: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let prefix = temp.path().as_os_str().encode_wide().count() + 1;
    ensure!(
        prefix < 109,
        "Use a shorter Windows test temporary directory"
    );
    let profile = temp.path().join("p".repeat(109 - prefix));
    let rt = match layout {
        Layout::Source => {
            let root = std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT")
                .context("Explicit source browser fixture required")?;
            runtime(Path::new(&root), &profile)?
        }
        Layout::Installed => {
            let app = std::env::var_os("VARIANT1_TEST_PLAYWRIGHT_APP")
                .context("Explicit relocated app required")?;
            BrowserRuntime::open(Path::new(&app), &profile, true)?.loopback_only()
        }
    };
    let mut selection = json!({"mode":"managed","headed":false,"command_timeout_s":20});
    if long_budget {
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
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/page", server.local_addr()?);
    let observed = Arc::new(Requests::default());
    let requests = observed.clone();
    let listener = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        while let Ok((stream, _)) = server.accept().await {
            let requests = requests.clone();
            connections.spawn(async move { requests.serve(stream).await });
        }
    });
    let result = async {
        let opened = invoke(json!({"action":"new_page","url":url})).await?;
        ensure!(opened.result["ok"] == true, "{}", opened.result);
        let root = profile.join("data/browser/profiles");
        let mut copies = Vec::new();
        for item in fs::read_dir(root)? {
            let path = item?.path().join("c/chrome-headless-shell.exe");
            if path.is_file() {
                copies.push(path);
            }
        }
        match layout {
            Layout::Source => ensure!(copies.is_empty(), "Unexpected source browser copy"),
            Layout::Installed => {
                ensure!(copies.len() == 1, "Expected one session-owned browser");
                let log = copies[0].with_file_name("debug.log");
                if !log.try_exists()? {
                    fs::write(&log, b"diagnostic fixture")?;
                }
            }
        }
        let view = invoke(json!({"action":"read"})).await?.result;
        let click = json!({"action":"click","document_epoch":view["state"]["document_epoch"],
            "target":entry(&view,"Download")?});
        let start = Instant::now();
        let reply = invoke(click).await?;
        Ok::<_, anyhow::Error>((reply, start.elapsed(), copies))
    }
    .await;
    let closed = rt.shutdown().await;
    listener.abort();
    let _ = listener.await;
    let (reply, elapsed, copies) = result?;
    closed?;
    for executable in copies {
        ensure!(!executable.try_exists()? && !executable.with_file_name("debug.log").try_exists()?);
    }
    let clicks = observed.clicks.load(Ordering::SeqCst);
    let downloads = observed.downloads.load(Ordering::SeqCst);
    let prefixes = observed.prefixes.load(Ordering::SeqCst);
    eprintln!("profile_utf16=109 long_budget={long_budget} clicks={clicks} gets={downloads} prefixes={prefixes} elapsed_ms={} ok={} code={} files={}",elapsed.as_millis(),reply.result["ok"],reply.result["code"],reply.downloads.len());
    assert_eq!((clicks, downloads, prefixes), (1, 1, 1));
    if long_budget {
        assert!(elapsed >= Duration::from_secs(7));
        assert_eq!(reply.result["ok"], true, "{}", reply.result);
        assert_eq!(reply.downloads.len(), 1);
        let store = variant1_runtime::artifacts::ArtifactStore::open(profile.join("output"))?;
        let file = reply
            .downloads
            .into_iter()
            .next()
            .unwrap()
            .publish(&store, "chat", "url:work")?;
        assert_eq!(file["state"], "completed");
        let data = store.read_bytes_scoped(
            file["artifact_ref"].as_str().context("Missing file")?,
            "chat",
        )?;
        assert_eq!(data, [vec![b'a'; 65536], vec![b'b'; 65536]].concat());
    } else {
        assert!(elapsed >= Duration::from_millis(5800));
        assert_eq!(reply.result["code"], "UNCONFIRMED", "{}", reply.result);
        assert_eq!(reply.result["ok"], false);
        assert!(reply.downloads.is_empty());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires a relocated Windows installation with managed Chromium"]
async fn relocated_installed_runtime_does_not_retry_a_slow_download() -> Result<()> {
    delayed_download(Layout::Installed, false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires a relocated Windows installation with managed Chromium"]
async fn relocated_installed_runtime_completes_a_delayed_download_with_long_budget() -> Result<()> {
    delayed_download(Layout::Installed, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local headless Chromium"]
async fn source_runtime_does_not_retry_a_slow_download() -> Result<()> {
    delayed_download(Layout::Source, false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local headless Chromium"]
async fn source_runtime_completes_a_delayed_download_with_long_budget() -> Result<()> {
    delayed_download(Layout::Source, true).await
}
