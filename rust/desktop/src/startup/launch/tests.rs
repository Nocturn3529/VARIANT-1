use super::*;

#[test]
fn only_packaged_production_is_eligible() {
    assert!(enabled(true, false));
    assert!(!enabled(true, true));
    assert!(!enabled(false, false));
    assert!(!enabled(false, true));
}

#[test]
fn finder_needs_both_the_bundle_and_a_specific_launch_cue() {
    let app = Some("app.variant1.desktop.native");
    let service = Some("application.app.variant1.desktop.native.15577.1");
    let uuid = Some("e16c6eaa-6c83-4329-85d1-9d84a28ada5b");
    let psn = ["-psn_0_431".into()];
    assert!(finder(&[], app, service, None));
    assert!(finder(&[], app, None, uuid));
    assert!(finder(&psn, app, None, None));
    for bundle in [
        None,
        Some("app.variant1.desktop.native.helper"),
        Some("x.app.variant1.desktop.native"),
    ] {
        assert!(!finder(&psn, bundle, None, None));
        assert!(!finder(&[], bundle, service, uuid));
    }
    for bad in [
        "application.app.variant1.desktop.native",
        "application.app.variant1.desktop.native.",
        "x.application.app.variant1.desktop.native.112.23",
        "application.app.variant1.desktop.native.helper.112.23",
        "application.app.variant1.desktop.native.112.23.extra",
        "application.app.variant1.desktop.native.112.",
        "application.app.variant1.desktop.native.112.23x",
    ] {
        assert!(!finder(&[], app, Some(bad), uuid));
    }
    for value in [
        None,
        Some(""),
        Some("abc"),
        Some("00000000-0000-0000-0000-000000000000"),
    ] {
        assert!(!finder(&[], app, None, value));
    }
}

#[test]
fn explicit_arguments_always_keep_their_own_behavior() {
    for args in [
        vec!["--trial-profile".into(), "/tmp/example".into()],
        vec!["--compare-profiles".into()],
        vec!["--compare-profiles=x".into()],
        vec!["-psn_0_2".into(), "--".into()],
        vec!["-psn_0_2".into(), "-psn_3_4".into()],
        vec!["-psn_0_".into()],
        vec!["-psn_1_2_3".into()],
        vec!["-psn_0_３".into()],
        vec!["-psn__3".into()],
        vec!["-psn_0_-2".into()],
    ] {
        assert!(!finder(
            &args,
            Some("app.variant1.desktop.native"),
            Some("application.app.variant1.desktop.native.12.3"),
            None
        ));
        assert!(!gio(
            &args,
            Some("/apps/app.desktop"),
            Some("123"),
            123,
            true
        ));
        assert!(!explorer(&args, true, true, false, None, [true; 3]));
    }
}

#[test]
fn linux_requires_the_launchers_own_pid_a_desktop_entry_and_a_display() {
    let file = Some("/share/applications/VARIANT-1.desktop");
    assert!(gio(&[], file, Some("123"), 123, true));
    for pid in [Some("0123"), Some("124"), Some(" 123"), None] {
        assert!(!gio(&[], file, pid, 123, true));
    }
    assert!(!gio(&[], file, Some("123"), 123, false));
    for path in [
        None,
        Some("foo.desktop"),
        Some("/foo.desktop/"),
        Some("/foo.desktop.sh"),
        Some("/.desktop"),
    ] {
        assert!(!gio(&[], path, Some("123"), 123, true));
    }
}

#[test]
fn windows_excludes_hidden_redirected_and_unrecognized_starts() {
    let silent = [true; 3];
    assert!(explorer(&[], true, true, false, None, silent));
    assert!(explorer(&[], true, true, false, Some(1), silent));
    assert!(!explorer(&[], true, true, false, Some(0), silent));
    assert!(!explorer(&[], false, true, false, None, silent));
    assert!(!explorer(&[], true, false, false, None, silent));
    assert!(!explorer(&[], true, true, true, None, silent));
    for index in 0..3 {
        let mut handles = silent;
        handles[index] = false;
        assert!(!explorer(&[], true, true, false, None, handles));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn unix_refuses_an_unknown_or_captured_stream_in_any_position() {
    use rustix::{fs::stat, io::Errno};
    let all_null = || std::array::from_fn(|_| stat("/dev/null"));
    assert!(null_streams(all_null()));
    let regular = tempfile::NamedTempFile::new().unwrap();
    for index in 0..3 {
        for other in [stat(regular.path()), stat("/dev/zero"), Err(Errno::BADF)] {
            let mut streams = all_null();
            streams[index] = other;
            assert!(!null_streams(streams));
        }
    }
}
