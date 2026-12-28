use super::*;
use std::{
    ffi::OsStr,
    fs,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

struct Fixture {
    root: tempfile::TempDir,
    profile: tempfile::TempDir,
    driver: PathBuf,
}

impl Fixture {
    fn new(platform: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let base = root.path().join("bin/cua-driver");
        let driver = base.join(match platform {
            "darwin" => "CuaDriver.app/Contents/MacOS/cua-driver",
            "win32" => "cua-driver.exe",
            _ => "cua-driver",
        });
        fs::create_dir_all(driver.parent().unwrap()).unwrap();
        fs::write(base.join("VERSION"), format!("{DRIVER_VERSION}\n")).unwrap();
        fs::write(&driver, b"inert driver fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&driver, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self {
            root,
            profile,
            driver,
        }
    }
    fn config(&self, platform: &'static str, packaged: bool, vars: &[(&str, &str)]) -> Config {
        Config::with_env(
            self.root.path(),
            self.profile.path(),
            packaged,
            platform,
            vars.iter().map(|(k, v)| ((*k).into(), (*v).into())),
        )
    }
}

#[test]
fn status_is_passive_and_never_claims_grants_from_an_installed_file() {
    let f = Fixture::new("darwin");
    let desktop = DesktopControl::from_config(f.config("darwin", true, &[]));
    let initial = json!({"platform":"darwin","can_request_permissions":true,"permissions":{"accessibility":null,"screen_recording":null},
        "driver":{"available":true,"version":DRIVER_VERSION,"state":"stopped"}});
    assert_eq!(desktop.status(), initial);
    assert_eq!(desktop.status(), initial);
    assert!(desktop.worker.lock().unwrap().is_none());
    fs::remove_file(&f.driver).unwrap();
    let status = desktop.status();
    assert_eq!(status["driver"]["state"], "unavailable");
    assert_eq!(status["can_request_permissions"], false);
    assert!(!status.to_string().contains(f.root.path().to_str().unwrap()));
}

#[test]
fn cached_permissions_belong_to_one_installation() {
    let f = Fixture::new("darwin");
    let ctl = DesktopControl::from_config(f.config("darwin", true, &[]));
    ctl.start(|_, _, shared| {
        shared.state().grants = Grants {
            accessibility: Some(true),
            recording: Some(true),
        };
        Ok(())
    })
    .unwrap();
    ctl.worker.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(ctl.status()["permissions"]["screen_recording"], true);
    #[cfg(unix)]
    {
        let backup = f.driver.with_file_name("old");
        fs::rename(&f.driver, &backup).unwrap();
        fs::copy(&backup, &f.driver).unwrap();
        let changed = ctl.status();
        assert_eq!(changed["driver"]["available"], true);
        assert!(changed["permissions"]["screen_recording"].is_null());
        assert!(changed["permissions"]["accessibility"].is_null());
    }
    fs::write(f.root.path().join("bin/cua-driver/VERSION"), b"0.58.1").unwrap();
    assert!(ctl.status()["permissions"]["screen_recording"].is_null());
    assert_eq!(ctl.status()["driver"]["state"], "unavailable");
}

#[test]
fn windows_and_linux_status_match_the_desktop_wire() {
    let win = Fixture::new("win32");
    let desktop = DesktopControl::from_config(win.config("win32", true, &[]));
    assert_eq!(
        desktop.status(),
        json!({"platform":"win32","can_request_permissions":false,"driver":{"available":true,"version":DRIVER_VERSION,"state":"stopped"}})
    );
    assert!(desktop.start(|_, _, _| panic!("must not start")).is_err());
    let linux = Fixture::new("linux");
    for (vars, session, route) in [
        (vec![], Value::Null, "unavailable"),
        (vec![("DISPLAY", ":2")], json!("x11"), "x11"),
        (
            vec![("WAYLAND_DISPLAY", "wayland")],
            json!("wayland"),
            "wayland",
        ),
        (
            vec![("WAYLAND_DISPLAY", "wayland"), ("DISPLAY", ":2")],
            json!("wayland"),
            "xwayland",
        ),
        (
            vec![("XDG_SESSION_TYPE", "Wayland"), ("DISPLAY", ":2")],
            json!("wayland"),
            "xwayland",
        ),
        (
            vec![
                ("WAYLAND_DISPLAY", "socket"),
                ("DISPLAY", ":1"),
                ("HYPRLAND_INSTANCE_SIGNATURE", "value"),
            ],
            json!("wayland"),
            "wayland",
        ),
        (
            vec![
                ("WAYLAND_DISPLAY", "socket"),
                ("DISPLAY", ":1"),
                ("HYPRLAND_INSTANCE_SIGNATURE", "value"),
                ("CUA_DRIVER_RS_ENABLE_WAYLAND", "0"),
            ],
            json!("wayland"),
            "xwayland",
        ),
    ] {
        let status = DesktopControl::from_config(linux.config("linux", true, &vars)).status();
        assert_eq!(status["session_type"], session);
        assert_eq!(status["window_backend"], route);
        assert_eq!(status["driver"]["state"], "stopped");
        assert!(status.get("permissions").is_none());
    }
}

#[test]
fn filters_credentials_selectors_and_telemetry_by_default() {
    let f = Fixture::new("linux");
    let cfg = f.config(
        "linux",
        false,
        &[
            ("VARIANT1_RUST_HOST", "private"),
            ("VARIANT1_SECRETSTORE_KEY", "private"),
            ("OPENAI_API_KEY", "private"),
            ("DYLD_INSERT_LIBRARIES", "private"),
            ("LD_PRELOAD", "private"),
            ("CUA_DRIVER_RS_TELEMETRY_ENABLED", "1"),
            ("LC_ALL", "C"),
            ("LC_API_TOKEN", "private"),
            ("DISPLAY", ":0"),
        ],
    );
    assert_eq!(cfg.env[OsStr::new("LC_ALL")], "C");
    assert_eq!(cfg.env[OsStr::new("DISPLAY")], ":0");
    assert_eq!(cfg.env[OsStr::new("DO_NOT_TRACK")], "1");
    assert_eq!(cfg.env[OsStr::new("CUA_DRIVER_RS_TELEMETRY_ENABLED")], "0");
    assert!(!cfg.env.values().any(|value| value == "private"));
    let opted_in = f.config("linux", false, &[("VARIANT1_CUA_TELEMETRY", "1")]);
    assert!(opted_in.env.is_empty());
}

#[test]
fn packaged_installation_never_uses_path_or_an_external_override() {
    let f = Fixture::new("linux");
    let other = Fixture::new("linux");
    let args = [
        ("VARIANT1_CUA_DRIVER", other.driver.to_str().unwrap()),
        ("PATH", other.driver.parent().unwrap().to_str().unwrap()),
    ];
    let bundled = f.config("linux", true, &args);
    assert_eq!(
        bundled.resolve().unwrap().executable,
        f.driver.canonicalize().unwrap()
    );
    let development = f.config("linux", false, &args);
    assert_eq!(
        development.resolve().unwrap().executable,
        other.driver.canonicalize().unwrap()
    );
    assert!(f
        .config("linux", true, &[("VARIANT1_CUA_DRIVER", "disabled")])
        .resolve()
        .is_err());
    fs::write(f.driver.with_file_name("VERSION"), b"invalid version").unwrap();
    assert!(bundled.resolve().is_err());
    fs::remove_file(&f.driver).unwrap();
    assert!(bundled.resolve().is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other.driver, &f.driver).unwrap();
        assert!(bundled.resolve().is_err());
    }
}

#[test]
fn a_duplicate_request_is_ignored_and_shutdown_cancels_and_joins_the_probe() {
    let f = Fixture::new("darwin");
    let ctl = DesktopControl::from_config(f.config("darwin", true, &[]));
    let (tx, rx) = mpsc::channel();
    let (done, fence) = mpsc::channel();
    assert!(ctl
        .start(move |_, _, shared| {
            shared.state().grants.accessibility = Some(true);
            tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !shared.closed() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            done.send(shared.closed()).unwrap();
            Ok(())
        })
        .unwrap());
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(ctl.status()["driver"]["state"], "waiting_permissions");
    assert_eq!(
        ctl.status()["permissions"],
        json!({"accessibility":true,"screen_recording":null})
    );
    assert!(!ctl.start(|_, _, _| panic!("duplicate")).unwrap());
    ctl.shutdown().unwrap();
    assert!(fence.try_recv().unwrap());
    ctl.shutdown().unwrap();
    assert_eq!(ctl.status()["can_request_permissions"], false);
    assert!(ctl.start(|_, _, _| panic!("already closed")).is_err());
}

#[test]
fn reports_failure_without_private_driver_output_and_clears_it_on_a_verified_result() {
    let f = Fixture::new("darwin");
    let ctl = DesktopControl::from_config(f.config("darwin", true, &[]));
    assert!(ctl.start(|_, _, _| Err(anyhow!("private output"))).unwrap());
    ctl.worker.lock().unwrap().take().unwrap().join().unwrap();
    let status = ctl.status();
    assert_eq!(status["driver"]["state"], "error");
    assert!(!status.to_string().contains("private output"));
    assert!(ctl
        .start(|_, _, shared| {
            shared.state().grants = Grants {
                accessibility: Some(true),
                recording: Some(true),
            };
            Ok(())
        })
        .unwrap());
    ctl.worker.lock().unwrap().take().unwrap().join().unwrap();
    let status = ctl.status();
    assert_eq!(status["driver"]["state"], "stopped");
    assert!(status["driver"].get("error").is_none());
    assert_eq!(
        status["permissions"],
        json!({"accessibility":true,"screen_recording":true})
    );
}

#[test]
fn only_the_pinned_driver_is_available_in_source_and_packaged_installs() {
    for platform in ["darwin", "linux", "win32"] {
        for packaged in [false, true] {
            let f = Fixture::new(platform);
            let ctl = DesktopControl::from_config(f.config(platform, packaged, &[]));
            let stamp = f.root.path().join("bin/cua-driver/VERSION");
            let unavailable = || {
                let status = ctl.status();
                assert_eq!(status["driver"]["available"], false, "{status}");
                assert_eq!(status["driver"]["state"], "unavailable");
                assert_eq!(status["can_request_permissions"], false);
                assert!(ctl.start(|_, _, _| panic!("must not probe")).is_err());
                assert!(ctl.worker.lock().unwrap().is_none());
            };
            fs::write(&stamp, "0.57.0\n").unwrap();
            unavailable();
            fs::remove_file(&stamp).unwrap();
            unavailable();
            fs::write(&stamp, format!("{DRIVER_VERSION}\r\n")).unwrap();
            assert_eq!(ctl.status()["driver"]["available"], true);
            fs::remove_file(&f.driver).unwrap();
            unavailable();
        }
    }
}
