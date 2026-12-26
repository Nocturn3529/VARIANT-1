use super::*;
use crate::{protocol::action_tests::fixture, Grants, State};
use std::sync::atomic::Ordering;

fn install() -> Installation {
    Installation {
        version: crate::DRIVER_VERSION.into(),
        executable: "/synthetic-driver".into(),
        identity: (1, 2, 3, 4),
    }
}

fn ready(shared: &Shared, driver: &Installation) {
    *shared.state() = State {
        probed: Some(driver.clone()),
        grants: Grants {
            accessibility: Some(true),
            recording: Some(true),
        },
        ..State::default()
    };
}

#[test]
fn stale_identity_waiting_denied_and_closed_never_pass_the_action_gate() {
    let driver = install();
    let shared = Shared::default();
    assert!(admitted(&driver, &shared, &|| false).is_err());
    ready(&shared, &driver);
    assert!(admitted(&driver, &shared, &|| false).is_ok());
    let mut changed = driver.clone();
    changed.identity.1 += 1;
    assert!(admitted(&changed, &shared, &|| false).is_err());
    assert!(admitted(&driver, &shared, &|| true).is_err());
    shared.state().waiting = true;
    assert!(admitted(&driver, &shared, &|| false).is_err());
    shared.state().waiting = false;
    shared.state().error = Some("unconfirmed");
    assert!(admitted(&driver, &shared, &|| false).is_err());
    ready(&shared, &driver);
    shared.closed.store(true, Ordering::Release);
    assert!(admitted(&driver, &shared, &|| false).is_err());
}

#[test]
fn revoked_grants_are_cached_and_never_trigger_an_action_or_prompt() {
    let driver = install();
    let shared = Shared::default();
    ready(&shared, &driver);
    let mut command = fixture(
        r#"
        for id in 2 3; do
            IFS= read -r check
            case "$check" in *'"name":"check_permissions","arguments":{"prompt":false}'*) ;; *) exit 9 ;; esac
            if [ "$id" = 2 ]; then
                printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"accessibility":true,"screen_recording":true}}'
            else
                printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"accessibility":true,"screen_recording":false}}'
            fi
        done
    "#,
    );
    let mut proxy =
        Proxy::actions(&mut command, crate::DRIVER_VERSION, &shared, &|| false).unwrap();
    recheck(&mut proxy, &driver, &shared, &|| false).unwrap();
    assert!(recheck(&mut proxy, &driver, &shared, &|| false).is_err());
    assert_eq!(shared.state().grants.recording, Some(false));
    assert!(admitted(&driver, &shared, &|| false).is_err());
}

#[test]
fn session_rechecks_then_retires_only_its_private_fixture_on_revocation() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let app = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
    let base = app.path().join("bin/cua-driver");
    let executable = base.join("CuaDriver.app/Contents/MacOS/cua-driver");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(base.join("VERSION"), crate::DRIVER_VERSION).unwrap();
    fs::write(
        &executable,
        r#"#!/bin/sh
        [ "$1" = stop ] && [ "$2" = --socket ] && [ "$#" = 3 ] || exit 1
        [ -z "$VARIANT1_SECRETSTORE_KEY" ] && [ "$DO_NOT_TRACK" = 1 ] || exit 2
        printf '%s\n' "$3" >> "$TMPDIR/stopped"
    "#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::with_env(
        app.path(),
        profile.path(),
        true,
        "darwin",
        [
            ("TMPDIR".into(), profile.path().as_os_str().to_owned()),
            ("VARIANT1_SECRETSTORE_KEY".into(), "synthetic".into()),
        ],
    );
    let driver = config.resolve().unwrap();
    let shared = Shared::default();
    ready(&shared, &driver);
    let mut command = fixture(
        r#"
        IFS= read -r check
        case "$check" in *'"name":"check_permissions","arguments":{"prompt":false}'*) ;; *) exit 5 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"accessibility":true,"screen_recording":true}}'
        IFS= read -r action
        case "$action" in *'"name":"fixture"'*) ;; *) exit 6 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"ok":true}}'
        IFS= read -r check
        case "$check" in *'"name":"check_permissions","arguments":{"prompt":false}'*) ;; *) exit 7 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"accessibility":false,"screen_recording":true}}'
        if IFS= read -r extra; then printf 'extra' > "$EXTRA"; fi
    "#,
    );
    let extra = profile.path().join("extra");
    command.env("EXTRA", &extra);
    let proxy = Proxy::actions(&mut command, crate::DRIVER_VERSION, &shared, &|| false).unwrap();
    let daemon = Daemon::fixture(&config, &driver).unwrap();
    let mut session = Session {
        connection: Some((proxy, daemon)),
    };
    let call = |session: &mut Session, queued: &mut bool| {
        session.call(
            "fixture",
            &serde_json::json!({}),
            &shared,
            &|| false,
            queued,
        )
    };
    let mut first = false;
    assert_eq!(call(&mut session, &mut first).unwrap()["ok"], true);
    assert!(first);
    let mut revoked = false;
    assert!(call(&mut session, &mut revoked).is_err());
    assert!(!revoked);
    assert!(session.connection.is_none());
    assert!(call(&mut session, &mut revoked).is_err());
    assert!(!revoked);
    assert_eq!(shared.state().grants.accessibility, Some(false));
    drop(session);
    assert!(!extra.exists());
    let stopped = fs::read_to_string(profile.path().join("stopped")).unwrap();
    assert_eq!(stopped.lines().count(), 1);
    let socket = std::path::Path::new(stopped.trim());
    assert!(socket.ends_with("driver.sock"));
    assert!(!socket.parent().unwrap().exists());
}
