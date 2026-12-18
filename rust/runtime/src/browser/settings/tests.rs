use super::*;

#[test]
fn catalog_preserves_the_options_and_defaults_for_all_modes() {
    let result = catalog();
    assert_eq!(
        result["modes"],
        json!(["embedded", "managed", "personal", "cdp", "cloud"])
    );
    assert_eq!(
        result["defaults"],
        json!({"headed":true,"command_timeout_s":10,
        "click_timeout_s":4, "navigation_timeout_s":30,"dialog_policy":"auto_dismiss",
        "record_sessions":false,"allow_private_urls":true,"evaluate_enabled":true})
    );
    assert_eq!(result["fields"].as_array().unwrap().len(), 12);
    assert_eq!(
        result["fields"][5],
        json!({"key":"command_timeout_s","type":"number",
        "min":1,"max":300,"modes":["managed","personal","cdp","cloud"]})
    );
    assert_eq!(result["fields"][11]["modes"], result["modes"]);
    for (i, id) in ["browserbase", "browser-use", "firecrawl"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            result["cloud_providers"][i],
            json!({"id":id,"credential_service":"browser"})
        );
        assert_eq!(result["fields"][1]["options"][i], id);
    }
}

#[test]
fn only_selected_options_round_trip() -> Result<()> {
    for value in [
        json!({"mode":"managed"}),
        json!({"mode":"managed","headed":false,"record_sessions":true,
            "command_timeout_s":1,"click_timeout_s":4,"navigation_timeout_s":300,
            "dialog_policy":"auto_accept","allow_private_urls":false,"evaluate_enabled":false}),
        json!({"mode":"personal","browser_id":"browser_201","profile_id":"personal_A-3","record_sessions":false}),
        json!({"mode":"cdp","cdp_url":"ws://[::1]:9222/devtools/browser/hello","dialog_policy":"auto_dismiss"}),
        json!({"mode":"cloud","cloud_provider":"browserbase","project_id":"one-2_3"}),
        json!({"mode":"cloud","cloud_provider":"firecrawl","evaluate_enabled":true}),
        json!({"mode":"cloud","cloud_provider":"browser-use","allow_private_urls":false}),
    ] {
        assert_eq!(normalize(&value)?, value);
    }
    Ok(())
}

#[test]
fn unknown_cross_mode_and_mistyped_options_are_never_silently_stored() {
    for value in [
        Value::Null,
        json!([]),
        json!({}),
        json!({"mode":"embedded"}),
        json!({"mode":"Managed"}),
        json!({"mode":"managed","headed":1}),
        json!({"mode":"managed","record_sessions":"false"}),
        json!({"mode":"managed","allow_private_urls":null}),
        json!({"mode":"managed","command_timeout_s":0}),
        json!({"mode":"managed","navigation_timeout_s":301}),
        json!({"mode":"managed","click_timeout_s":2.0}),
        json!({"mode":"managed","dialog_policy":"continue"}),
        json!({"mode":"managed","browser_id":"extra"}),
        json!({"mode":"managed","api_key":"sentinel"}),
        json!({"mode":"managed","sentinel":"secret"}),
        json!({"mode":"personal","browser_id":"chrome"}),
        json!({"mode":"personal","profile_id":"p7"}),
        json!({"mode":"cdp"}),
        json!({"mode":"cdp","cdp_url":"http://localhost","headed":true}),
        json!({"mode":"cdp","cdp_url":"http://localhost","record_sessions":false}),
        json!({"mode":"cloud","cloud_provider":"browserbase"}),
        json!({"mode":"cloud","cloud_provider":"other"}),
        json!({"mode":"cloud","cloud_provider":"browser-use","executable_path":"sentinel"}),
        json!({"mode":"cloud","cloud_provider":"firecrawl","cdp_url":"ws://localhost"}),
        json!({"mode":"cloud","cloud_provider":"browserbase","project_id":"sk-sentinel"}),
        json!({"mode":"cloud","cloud_provider":"browserbase","project_id":"a".repeat(201)}),
    ] {
        let error = normalize(&value).unwrap_err().to_string();
        assert!(!error.contains("sentinel"));
    }
}

#[test]
fn personal_selection_is_two_identifiers_only() {
    for id in [
        "",
        " ",
        "..",
        "/root",
        "a/b",
        r"..\x",
        "profile:token",
        "Aux",
        "com1",
        "NUL.",
        "hello\n",
        "é",
        "~",
        "C:",
        "%2f",
        "github_pat_sentinel",
        &"a".repeat(129),
    ] {
        for key in ["browser_id", "profile_id"] {
            let mut row = json!({"mode":"personal","browser_id":"chrome","profile_id":"p7"});
            row[key] = json!(id);
            assert!(normalize(&row).is_err());
        }
    }
}

#[test]
fn managed_browser_paths_cannot_select_user_programs_or_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    let fake = root.path().join("chrome");
    std::fs::write(&fake, b"#!/bin/sh\nexit 0\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))?;
        symlink(&fake, root.path().join("chromium"))?;
    }
    for path in [
        json!(""),
        json!("chrome"),
        json!("/bin/sh"),
        json!("/usr/bin/python3"),
        json!(fake),
        json!(root.path().join("chromium")),
        json!(r"\\host\share\chrome.exe"),
        json!("/Applications/../Applications/Chromium.app/Contents/MacOS/Chromium"),
    ] {
        assert!(normalize(&json!({"mode":"managed","executable_path":path})).is_err());
    }
    Ok(())
}

#[test]
fn cdp_lease_uses_the_endpoint_authority_across_aliases() -> Result<()> {
    let key = cdp_authority("http://localhost:9222")?;
    for address in [
        "ws://127.0.0.1:9222/devtools/browser/a",
        "http://LOCALHOST.:9222/",
        "http://127.5.1.2:9222",
        "ws://[::1]:9222",
        "wss://[::ffff:127.0.0.1]:9222/a",
    ] {
        assert_eq!(cdp_authority(address)?, key);
    }
    assert_eq!(
        cdp_authority("ws://localhost")?,
        cdp_authority("http://127.0.0.1:80")?
    );
    assert_eq!(
        cdp_authority("https://localhost")?,
        cdp_authority("wss://[::1]:443")?
    );
    assert_ne!(cdp_authority("ws://localhost:9000/")?, key);
    Ok(())
}

#[test]
fn cdp_never_accepts_a_secret_or_ambiguous_authority() {
    for address in [
        "http://example.test",
        "ws://localhost.example.test",
        "https://example.test",
        "wss://example.test",
        "ws://localhost?token=sentinel",
        "ws://localhost/path#sentinel",
        "ws://localhost?",
        "http://localhost/#",
        "http://sentinel@localhost/",
        "wss://user:sentinel@localhost",
        "http://@127.0.0.1",
        "ws://localhost:0",
        "ws://localhost:65536",
        "http://localhost:",
        "ws:///localhost",
        "http://local%68ost",
        "ws://localhost/keys%3Dsentinel",
        "file://localhost",
        "http:\\localhost",
        "http://localhost/\n",
    ] {
        let error = normalize(&json!({"mode":"cdp","cdp_url":address}))
            .unwrap_err()
            .to_string();
        assert!(!error.contains("sentinel"));
    }
}

#[tokio::test]
async fn navigation_never_relaxes_the_scheme_or_userinfo_policy() {
    for address in [
        "about:blank",
        "https://example.test/path?q=hello%20world#section",
        "http://[::1]:8080/",
        "https://例え.テスト/hello",
        "http://localhost",
    ] {
        assert!(navigation(address).is_ok());
        assert!(permitted(address, true).await);
    }
    for address in [
        "about:config",
        "about:blank#fragment",
        "file:///tmp/foo",
        "javascript:alert()",
        "data:text/html,a",
        "ws://localhost",
        "http://",
        "http:///example.test",
        "http:example.test",
        "https://name:sentinel@example.test",
        "https://@example.test",
        "http://example.test:\n",
        "https://a:0/",
        "https://.example",
        "https://a..b/",
        "http://example.test/%00",
        "https://example.test/%0d%0a",
        "https://example.test/a b",
        "http://a\\b",
        &format!("https://example.test/{}", "x".repeat(16384)),
    ] {
        assert!(navigation(address).is_err());
        assert!(!permitted(address, true).await);
    }
}

#[tokio::test]
async fn private_policy_rejects_nonpublic_numeric_forms_without_dns() {
    for address in [
        "http://localhost.",
        "http://a.localhost",
        "http://127.0.0.1",
        "http://127.1",
        "http://2130706433",
        "http://0x7f000001",
        "http://10.0.0.1",
        "http://172.31.0.1",
        "http://192.168.0.1",
        "http://169.254.169.254",
        "http://100.64.0.1",
        "http://192.0.2.9",
        "http://198.19.0.1",
        "http://0.0.0.0",
        "http://224.0.0.1",
        "http://255.255.255.255",
        "http://[::]",
        "http://[::1]",
        "http://[::ffff:c0a8:1]",
        "http://[fd00::1]",
        "http://[fe80::1]",
        "http://[2001:db8::1]",
        "http://[2002:7f00:1::1]",
        "http://[ff02::1]",
    ] {
        assert!(!permitted(address, false).await, "{address}");
    }
    for address in [
        "about:blank",
        "https://8.8.8.8",
        "http://[2606:4700:4700::1111]",
    ] {
        assert!(permitted(address, false).await);
    }
}
