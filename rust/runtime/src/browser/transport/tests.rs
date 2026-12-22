use super::*;
use serde_json::json;
use std::{
    env, fs,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
};
use tokio::time::timeout;
use variant1_execution_hosts::Transport;

fn source_config(app: &Path, root: &Path) -> crate::browser::core::Config {
    crate::browser::core::Config {
        app: app.to_owned(),
        installed: false,
        profiles: root.to_owned(),
        db: root.join("browser.sqlite3"),
        lookup: None,
        local_only: true,
    }
}

const MODE: &str = "VARIANT1_TEST_DRIVER_PIPE";
const READY: &[u8] = b"\0driver-ready\0";
const TIMEOUT: Duration = Duration::from_secs(6);

#[test]
fn framing_limits_raw_bytes_and_preserves_adjacent_messages() -> Result<()> {
    let value = json!({"text":"你好 👋","items":[1,true,null]});
    let raw = serde_json::to_vec(&value)?;
    assert!(encode(&value, raw.len() - 1).is_err());
    let frame = encode(&value, raw.len())?;
    assert_eq!(&frame[..4], &(raw.len() as u32).to_le_bytes());
    let mut pending = VecDeque::new();
    for byte in &frame[..frame.len() - 1] {
        pending.push_back(*byte);
        assert!(decode(&mut pending)?.is_none());
    }
    pending.push_back(*frame.last().unwrap());
    pending.extend(encode(&json!({"id":42}), MAX)?);
    assert_eq!(decode(&mut pending)?, Some(value));
    assert_eq!(decode(&mut pending)?, Some(json!({"id":42})));
    for n in [0, (MAX + 1) as u32, u32::MAX] {
        assert!(decode(&mut VecDeque::from(n.to_le_bytes())).is_err());
    }
    Ok(())
}

fn fixture_args() -> Vec<String> {
    let module = module_path!().split_once("::").unwrap().1;
    vec![
        "--exact".into(),
        format!("{module}::pipe_fixture"),
        "--ignored".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
    ]
}

#[test]
#[ignore = "isolated child used by Playwright transport tests"]
fn pipe_fixture() -> Result<()> {
    let Ok(mode) = env::var(MODE) else {
        return Ok(());
    };
    if mode == "child" {
        std::thread::sleep(Duration::from_secs(15));
        return Ok(());
    }
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut next = || -> Result<Value> {
        let mut header = [0u8; 4];
        stdin.read_exact(&mut header)?;
        let size = u32::from_le_bytes(header) as usize;
        ensure!(size <= MAX);
        let mut bytes = vec![0; size];
        stdin.read_exact(&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    stdout.write_all(READY)?;
    stdout.flush()?;
    match mode.as_str() {
        "fragment" => {
            let payload = encode(&json!({"method":"onEvent","guid":"α"}), MAX)?;
            stdout.write_all(&payload[..2])?;
            stdout.flush()?;
            assert_eq!(next()?, json!("header"));
            stdout.write_all(&payload[2..11])?;
            stdout.flush()?;
            assert_eq!(next()?, json!("body"));
            stdout.write_all(&payload[11..])?;
            stdout.write_all(&encode(&json!({"id":2}), MAX)?)?;
            stdout.flush()?;
        }
        "malformed" => {
            io::stderr().write_all(&b"private-stderr".repeat(32_768))?;
            stdout.write_all(&14u32.to_le_bytes())?;
            stdout.write_all(b"private-stdout")?;
            stdout.flush()?;
        }
        "duplex" => {
            stdout.write_all(&encode(&json!("a".repeat(700_000)), MAX)?)?;
            stdout.flush()?;
            let input = next()?;
            stdout.write_all(&encode(&input, MAX)?)?;
            stdout.flush()?;
        }
        #[cfg(unix)]
        "detached" => {
            use std::os::unix::process::CommandExt;
            let mut command = Command::new(env::current_exe()?);
            command
                .args(fixture_args())
                .env(MODE, "child")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn()?;
            stdout.write_all(&encode(
                &json!({"child":child.id(),"driver":std::process::id()}),
                MAX,
            )?)?;
            stdout.flush()?;
            let _ = next();
            child.kill()?;
            child.wait()?;
            return Ok(());
        }
        #[cfg(unix)]
        "lost-host" => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let mut driver = runtime.block_on(fixture("detached"))?;
            let status = runtime.block_on(driver.recv())?;
            stdout.write_all(&encode(&status, MAX)?)?;
            stdout.flush()?;
            std::process::exit(0);
        }
        "stall" => {
            let mut child = Command::new(env::current_exe()?)
                .args(fixture_args())
                .env(MODE, "child")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            stdout.write_all(&encode(&json!({"pid":child.id()}), MAX)?)?;
            stdout.flush()?;
            child.wait()?;
        }
        _ => unreachable!(),
    }
    let _ = next();
    Ok(())
}

async fn fixture(mode: &str) -> Result<Driver> {
    let directory = if mode == "detached" && env::var(MODE).as_deref() == Ok("lost-host") {
        tempfile::tempdir_in(env::current_dir()?)?
    } else {
        tempfile::tempdir()?
    };
    let cwd = directory.path().to_str().unwrap().to_owned();
    let mut argv = vec![env::current_exe()?.to_str().unwrap().to_owned()];
    argv.extend(fixture_args());
    let spec = SpawnSpec {
        argv,
        cwd: cwd.clone(),
        env: [("HOME".into(), cwd), (MODE.into(), mode.into())].into(),
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    };
    let driver = Driver::spawn(spec, directory)?;
    timeout(TIMEOUT, async {
        let process = &driver.session.as_ref().unwrap().process;
        let mut buffer = Vec::new();
        while !buffer.ends_with(READY) {
            ensure!(buffer.len() < 4096);
            let mut byte = [0];
            match process.read(Stream::Stdout, &mut byte) {
                Ok(0) => anyhow::bail!("test worker quit early"),
                Ok(_) => buffer.push(byte[0]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => sleep(POLL).await,
                Err(e) => return Err(e.into()),
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(driver)
}

#[tokio::test]
async fn receive_cancellation_keeps_partial_prefix_and_body() -> Result<()> {
    let mut driver = fixture("fragment").await?;
    for (n, word) in [(2, "header"), (11, "body")] {
        timeout(TIMEOUT, async {
            while driver.pending.len() < n {
                assert!(timeout(Duration::from_millis(30), driver.recv())
                    .await
                    .is_err());
            }
        })
        .await?;
        assert_eq!(driver.pending.len(), n);
        driver.send(&json!(word)).await?;
    }
    assert_eq!(timeout(TIMEOUT, driver.recv()).await??["guid"], "α");
    assert_eq!(timeout(TIMEOUT, driver.recv()).await??["id"], 2);
    driver.shutdown().await?;
    driver.shutdown().await?;
    assert!(driver.send(&json!({})).await.is_err());
    assert!(driver.recv().await.is_err());
    Ok(())
}

#[tokio::test]
async fn simultaneous_large_pipe_writes_do_not_deadlock() -> Result<()> {
    let mut driver = fixture("duplex").await?;
    let message = json!({"value":"b".repeat(800_000)});
    timeout(TIMEOUT, driver.send(&message)).await??;
    assert_eq!(
        timeout(TIMEOUT, driver.recv())
            .await??
            .as_str()
            .unwrap()
            .len(),
        700_000
    );
    assert_eq!(timeout(TIMEOUT, driver.recv()).await??, message);
    driver.shutdown().await
}

#[tokio::test]
async fn malformed_output_and_diagnostics_do_not_leak() -> Result<()> {
    let mut driver = fixture("malformed").await?;
    let error = timeout(TIMEOUT, driver.recv()).await?.unwrap_err();
    assert_eq!(format!("{error:#}"), MALFORMED);
    assert!(driver.send(&json!({})).await.is_err());
    driver.shutdown().await
}

#[tokio::test]
async fn drop_and_shutdown_retire_a_stalled_driver_and_its_children() -> Result<()> {
    for explicit in [true, false] {
        let mut driver = fixture("stall").await?;
        let child = timeout(TIMEOUT, driver.recv()).await??["pid"]
            .as_u64()
            .unwrap() as u32;
        let session = driver.session.as_ref().unwrap();
        let pids = [session.process.pid(), child];
        let path = session.directory.path().to_owned();
        assert!(pids.iter().all(|pid| crate::identity::birth(*pid).is_ok()));
        let huge = json!("b".repeat(2_000_000));
        assert!(timeout(Duration::from_millis(60), driver.send(&huge))
            .await
            .is_err());
        assert!(driver.send(&json!("retry")).await.is_err());
        if explicit {
            timeout(TIMEOUT, driver.shutdown()).await??;
        }
        drop(driver);
        timeout(TIMEOUT, async {
            while path.exists() || pids.iter().any(|pid| crate::identity::birth(*pid).is_ok()) {
                sleep(POLL).await;
            }
        })
        .await?;
        assert!(!path.exists());
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn eof_allows_the_driver_to_reap_detached_children_even_on_host_loss() -> Result<()> {
    for action in ["drop", "shutdown", "lost-host"] {
        let mut driver = fixture(if action == "lost-host" {
            "lost-host"
        } else {
            "detached"
        })
        .await?;
        let ids = timeout(TIMEOUT, driver.recv()).await??;
        let child = ids["child"].as_u64().unwrap() as u32;
        let pid = ids["driver"].as_u64().unwrap() as u32;
        if action != "lost-host" {
            assert_eq!(unsafe { libc::getsid(child as i32) }, child as i32);
            assert!(crate::identity::birth(pid).is_ok());
        }
        if action == "drop" {
            drop(driver);
        } else {
            timeout(TIMEOUT, driver.shutdown()).await??;
        }
        timeout(TIMEOUT, async {
            while [pid, child]
                .into_iter()
                .any(|id| crate::identity::birth(id).is_ok())
            {
                sleep(POLL).await;
            }
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "explicit local Playwright driver checkout only"]
async fn pinned_playwright_initializes_without_a_browser() -> Result<()> {
    let Some(root) = env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").map(PathBuf::from) else {
        return Ok(());
    };
    let home = tempfile::tempdir()?;
    ensure!(Driver::availability(&root, false).is_some());
    let mut driver = Driver::start(
        &source_config(&root, home.path()),
        home.path(),
        &Value::Null,
    )
    .await?;
    let init = json!({"id":1,"guid":"","method":"initialize","params":{"sdkLanguage":"python"},
        "metadata":{"wallTime":0,"apiName":"initialize","internal":true}});
    timeout(Duration::from_secs(25), async {
        driver.send(&init).await?;
        for _ in 0..256 {
            let event = driver.recv().await?;
            if event["id"] == 1 {
                ensure!(
                    event["result"]["playwright"]["guid"].is_string(),
                    "driver initialization failed"
                );
                return Ok(());
            }
        }
        anyhow::bail!("missing initialization response")
    })
    .await??;
    driver.shutdown().await?;
    assert_eq!(fs::read_dir(home.path())?.count(), 0);
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires VARIANT1_TEST_PLAYWRIGHT_ROOT pointing to the pinned local driver"]
async fn source_managed_drivers_isolate_short_scratch_without_copying_chromium() -> Result<()> {
    let app =
        PathBuf::from(env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").context("Missing app root")?);
    let temp = tempfile::tempdir()?;
    let config = source_config(&app, &temp.path().join("profiles"));
    let home = config.profiles.join("native/chat/runtime");
    let managed = json!({"mode":"managed","headed":false});
    let mut first = Driver::start(&config, &home, &managed).await?;
    let mut second = Driver::start(&config, &home, &managed).await?;
    let scratch = |driver: &Driver| driver.session.as_ref().unwrap().directory.path().to_owned();
    let left = scratch(&first);
    let right = scratch(&second);
    assert_eq!(left.parent(), Some(config.profiles.as_path()));
    assert_eq!(right.parent(), left.parent());
    assert_ne!(left, right);
    assert!(first.chromium.is_none() && second.chromium.is_none());
    first.shutdown().await?;
    assert!(!left.exists() && right.is_dir());
    second.shutdown().await?;
    assert!(!right.exists());
    for mode in ["personal", "cdp", "cloud"] {
        let mut driver = Driver::start(&config, &home, &json!({"mode":mode})).await?;
        assert_eq!(scratch(&driver).parent(), Some(home.as_path()));
        assert!(driver.chromium.is_none());
        driver.shutdown().await?;
    }
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires VARIANT1_TEST_PLAYWRIGHT_ROOT and pinned local headless Chromium"]
async fn managed_driver_has_room_for_playwright_artifacts_at_profile_limit() -> Result<()> {
    use crate::{bridge::Cancellation, browser::BrowserRuntime};
    use std::os::windows::ffi::OsStrExt;

    let root =
        PathBuf::from(env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").context("Missing app root")?);
    let tmp = tempfile::tempdir()?;
    let prefix = tmp.path().as_os_str().encode_wide().count() + 1;
    // At 109 UTF-16 units Chromium's cache index directory occupies 247.
    ensure!(prefix < 109, "Use a shorter test temporary directory");
    let profile = tmp.path().join("a".repeat(109 - prefix));
    let browser = BrowserRuntime::open(&root, &profile, false)?.loopback_only();
    let result = browser
        .execute(
            json!({"owner_chat_id":"a","run_id":"run","tab_id":"url:work","action":"new_page","url":"about:blank"}),
            json!({"mode":"managed","headed":false,"record_sessions":false}),
            Cancellation::default(),
        )
        .await;
    browser.shutdown().await?;
    let reply = result?;
    ensure!(reply["ok"] == true, "Browser launch failed: {reply}");
    Ok(())
}

fn binary(path: &Path) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, b"fixture")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn layout(root: &Path, installed: bool) -> Result<(PathBuf, PathBuf)> {
    let (driver, browsers) = if installed {
        let dir = root.join("runtimes/playwright");
        (dir.join("driver"), dir.join("browsers"))
    } else {
        let site = root.join(if cfg!(windows) {
            "backend/.venv/Lib/site-packages"
        } else {
            "backend/.venv/lib/python3.12/site-packages"
        });
        let wheel = site.join("playwright-1.61.0.dist-info");
        fs::create_dir_all(&wheel)?;
        fs::write(
            wheel.join("METADATA"),
            "Name: playwright\nVersion: 1.61.0\n",
        )?;
        (
            site.join("playwright/driver"),
            root.join("backend/.playwright-browsers"),
        )
    };
    let package = driver.join("package");
    fs::create_dir_all(package.join("lib"))?;
    let node = driver.join(if cfg!(windows) { "node.exe" } else { "node" });
    binary(&node)?;
    for name in ["cli.js", "lib/coreBundle.js", "lib/utilsBundle.js"] {
        fs::write(package.join(name), b"fixture")?;
    }
    fs::write(
        package.join("package.json"),
        br#"{"name":"playwright-core","version":"1.61.1-beta-1782139630000"}"#,
    )?;
    fs::write(
        package.join("browsers.json"),
        br#"{"browsers":[
        {"name":"chromium","revision":"1228"},{"name":"chromium-headless-shell","revision":"1228"},
        {"name":"ffmpeg","revision":"1011"},{"name":"winldd","revision":"1007"}
    ]}"#,
    )?;
    Ok((node, browsers))
}

#[test]
fn discovery_is_profile_specific_and_private() -> Result<()> {
    for installed in [false, true] {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        let (node, browsers) = layout(root.path(), installed)?;
        assert!(Driver::availability(root.path(), !installed).is_none());
        assert_eq!(
            Driver::availability(root.path(), installed),
            Some((false, false, false))
        );
        let runtime = Runtime::discover(root.path(), installed)?;
        let (spec, session) = runtime.prepare(home.path())?;
        assert!(!spec.shell && spec.transport == Transport::Pipe);
        assert_eq!(spec.argv.len(), 3);
        assert_eq!(
            Path::new(&spec.argv[0]).canonicalize()?,
            node.canonicalize()?
        );
        assert_eq!(
            Path::new(&spec.argv[1]).canonicalize()?,
            node.parent()
                .unwrap()
                .join("package/cli.js")
                .canonicalize()?
        );
        assert_eq!(spec.argv[2], "run-driver");
        for key in ["HOME", "USERPROFILE", "TEMP", "XDG_CACHE_HOME", "APPDATA"] {
            assert_eq!(spec.env[key], spec.cwd);
        }
        for key in [
            "NODE_OPTIONS",
            "NODE_PATH",
            "HTTPS_PROXY",
            "VARIANT1_SECRETSTORE_KEY",
            "VARIANT1_RUST_HOST",
            "PLAYWRIGHT_NODEJS_PATH",
            "DEBUG",
            "PWDEBUG",
        ] {
            assert!(!spec.env.contains_key(key));
        }
        assert_eq!(spec.env["PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD"], "1");
        #[cfg(target_os = "linux")]
        assert_eq!(spec.env["LC_CTYPE"], "C.UTF-8");
        assert_eq!(
            Path::new(&spec.cwd).canonicalize()?,
            session.path().canonicalize()?
        );
        assert_eq!(
            session.path().parent().unwrap().canonicalize()?,
            home.path().canonicalize()?
        );
        assert!(!browsers.exists());
        drop(session);
        assert_eq!(fs::read_dir(home.path())?.count(), 0);
        fs::create_dir(&browsers)?;
        runtime.prepare(home.path())?;
        let package = node.parent().unwrap().join("package");
        fs::write(
            package.join("package.json"),
            br#"{"name":"playwright-core","version":"1.61.1-beta-other"}"#,
        )?;
        assert!(Driver::availability(root.path(), installed).is_none());
        layout(root.path(), installed)?;
        fs::write(
            package.join("browsers.json"),
            br#"{"browsers":[{"name":"chromium","revision":"1234"}]}"#,
        )?;
        assert!(Driver::availability(root.path(), installed).is_none());
        layout(root.path(), installed)?;
        fs::hard_link(&node, root.path().join("alias"))?;
        assert!(Driver::availability(root.path(), installed).is_none());
    }
    Ok(())
}

#[test]
fn require_both_marker_and_executable_for_each_present_browser() -> Result<()> {
    let app = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let (_, browsers) = layout(app.path(), true)?;
    let runtime = Runtime::discover(app.path(), true)?;
    assert_eq!(
        Driver::availability(app.path(), true),
        Some((false, false, false))
    );
    let [chrome, shell] = layout::browser_locations()?;
    let (ffmpeg_dir, ffmpeg) = layout::ffmpeg_location()?;
    for (kind, relative, expected) in [
        ("chromium-1228", chrome, (true, false, false)),
        (ffmpeg_dir, ffmpeg, (true, false, true)),
        ("chromium_headless_shell-1228", shell, (true, true, true)),
    ] {
        let dir = browsers.join(kind);
        fs::create_dir_all(&dir)?;
        assert!(Driver::availability(app.path(), true).is_none());
        assert!(runtime.prepare(home.path()).is_err());
        fs::write(dir.join("INSTALLATION_COMPLETE"), [])?;
        assert!(Driver::availability(app.path(), true).is_none());
        assert!(runtime.prepare(home.path()).is_err());
        binary(&dir.join(relative))?;
        assert_eq!(Driver::availability(app.path(), true), Some(expected));
        runtime.prepare(home.path())?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn no_linked_package_browser_or_home_is_accepted() -> Result<()> {
    use std::os::unix::fs::symlink;
    let app = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let external = tempfile::tempdir()?;
    let (node, browsers) = layout(app.path(), true)?;
    let runtime = Runtime::discover(app.path(), true)?;
    let alias = home.path().join("alias");
    symlink(external.path(), &alias)?;
    assert!(runtime.prepare(&alias).is_err());
    symlink(external.path(), &browsers)?;
    assert!(runtime.prepare(home.path()).is_err());
    fs::remove_file(&browsers)?;
    let dir = browsers.join("chromium-1228");
    let exe = dir.join(layout::browser_locations()?[0]);
    fs::create_dir_all(exe.parent().unwrap())?;
    fs::write(dir.join("INSTALLATION_COMPLETE"), [])?;
    symlink(&node, &exe)?;
    assert!(runtime.prepare(home.path()).is_err());
    fs::remove_file(exe)?;
    binary(&dir.join(layout::browser_locations()?[0]))?;
    symlink(external.path(), browsers.join(layout::ffmpeg_location()?.0))?;
    assert!(runtime.prepare(home.path()).is_err());
    assert!(Driver::availability(app.path(), true).is_none());
    let cli = node.parent().unwrap().join("package/cli.js");
    fs::remove_file(&cli)?;
    symlink(node, cli)?;
    assert!(Driver::availability(app.path(), true).is_none());
    assert_eq!(fs::read_dir(external.path())?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn absent_driver_errors_hide_local_settings() -> Result<()> {
    let app = tempfile::tempdir()?;
    let path = app.path().join("private-name");
    let error = Driver::start(&source_config(&path, &path), &path, &Value::Null)
        .await
        .err()
        .unwrap();
    assert_eq!(format!("{error:#}"), UNAVAILABLE);
    assert!(!path.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn installed_default_is_local_and_respects_an_explicit_executable() {
    for mode in ["managed", "personal"] {
        let defaults = json!({"mode":mode});
        assert_eq!(layout::bundled_chromium(false, &defaults), None);
        assert_eq!(layout::bundled_chromium(true, &defaults), Some(false));
        assert_eq!(
            layout::bundled_chromium(true, &json!({"mode":mode,"headed":false})),
            Some(true)
        );
    }
    for mode in ["cdp", "cloud", "embedded"] {
        assert_eq!(layout::bundled_chromium(true, &json!({"mode":mode})), None);
    }
    let custom = json!({"mode":"managed","executable_path":r"C:\Program Files\Google\Chrome\Application\chrome.exe"});
    assert_eq!(layout::bundled_chromium(true, &custom), None);
}

#[cfg(windows)]
#[test]
fn private_chromium_copies_only_the_selected_executable_tree() -> Result<()> {
    let app = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let (_, browsers) = layout(app.path(), true)?;
    let runtime = Runtime::discover(app.path(), true)?;
    let [chrome, shell] = layout::browser_locations()?;
    let mut sources = Vec::new();
    for (dir, relative) in [
        ("chromium-1228", chrome),
        ("chromium_headless_shell-1228", shell),
    ] {
        let folder = browsers.join(dir);
        let executable = folder.join(relative);
        binary(&executable)?;
        fs::write(&executable, dir)?;
        fs::write(folder.join("INSTALLATION_COMPLETE"), [])?;
        let here = executable.parent().unwrap();
        fs::create_dir_all(here.join("locales/empty"))?;
        fs::write(here.join("locales/el.pak"), vec![42; 131073])?;
        fs::write(here.join("other.dll"), dir)?;
        sources.push(executable);
    }
    let mut staged = Vec::new();
    for (i, original) in sources.iter().enumerate() {
        let (_, dir) = runtime.prepare(home.path())?;
        let copied = PathBuf::from(runtime.copy_chromium(dir.path(), i == 1)?);
        let location = copied.parent().unwrap();
        assert!(copied
            .canonicalize()?
            .starts_with(dir.path().canonicalize()?));
        assert_eq!(copied.file_name(), original.file_name());
        assert_eq!(fs::read(&copied)?, fs::read(original)?);
        assert_ne!(fs::read(&copied)?, fs::read(&sources[1 - i])?);
        assert_eq!(fs::read(location.join("other.dll"))?, fs::read(original)?);
        assert!(location.join("locales/empty").is_dir());
        assert_eq!(fs::read(location.join("locales/el.pak"))?, vec![42; 131073]);
        assert_eq!(fs::read_dir(location)?.count(), 3);
        fs::write(location.join("other.dll"), "session-only")?;
        fs::write(location.join("debug.log"), "session-only")?;
        assert_eq!(
            fs::read(original.with_file_name("other.dll"))?,
            fs::read(original)?
        );
        assert!(!original.with_file_name("debug.log").exists());
        staged.push((dir, copied));
    }
    assert_ne!(staged[0].0.path(), staged[1].0.path());
    for (dir, path) in staged {
        dir.close()?;
        assert!(!path.exists());
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn private_chromium_rejects_linked_siblings_and_overlong_paths() -> Result<()> {
    let app = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let (_, browsers) = layout(app.path(), true)?;
    let runtime = Runtime::discover(app.path(), true)?;
    let revision = browsers.join("chromium_headless_shell-1228");
    let executable = revision.join(layout::browser_locations()?[1]);
    binary(&executable)?;
    fs::write(revision.join("INSTALLATION_COMPLETE"), [])?;
    let parent = executable.parent().unwrap();
    let foreign = app.path().join("external.dll");
    fs::write(&foreign, "outside")?;
    let rejected = || -> Result<()> {
        let (_, dir) = runtime.prepare(home.path())?;
        assert!(runtime.copy_chromium(dir.path(), true).is_err());
        dir.close()?;
        assert_eq!(fs::read_dir(home.path())?.count(), 0);
        assert_eq!(fs::read(&foreign)?, b"outside");
        Ok(())
    };
    let dll = parent.join("sibling.dll");
    fs::hard_link(&foreign, &dll)?;
    rejected()?;
    fs::remove_file(&dll)?;
    match std::os::windows::fs::symlink_dir(home.path(), parent.join("redirect")) {
        Ok(()) => {
            rejected()?;
            fs::remove_dir(parent.join("redirect"))?;
        }
        Err(err) if err.raw_os_error() == Some(1314) => {}
        Err(err) => return Err(err.into()),
    }
    // Windows limits use UTF-16 units, including both halves of each supplementary character.
    let deep = parent.join("𐐀".repeat(75));
    fs::create_dir_all(&deep)?;
    fs::write(deep.join("p".repeat(120)), b"x")?;
    rejected()?;
    Ok(())
}
