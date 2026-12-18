use super::fixture::{CLIENT, config, pending};
use super::*;
use crate::accounts::{Accounts, Action, Provider, Stage, parse};
use serde_json::json;
use std::time::{Duration, Instant};

fn ready(now: Instant, stored: bool) -> Accounts {
    let (mut panel, read) = Accounts::open(now);
    let snapshot = config(read["request_id"].as_str().unwrap(), stored, 7);
    panel.receive(parse(snapshot, now).unwrap(), now);
    assert!(
        panel
            .status(Provider::Google)
            .is_some_and(|s| s.available && s.stored == stored)
    );
    panel
}

#[test]
fn reviewed_client_and_scope_must_match_the_exact_sign_in_link() {
    let valid = pending("request")["verification_url"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(valid_address(&valid, CLIENT));
    assert!(valid_address(&valid.replace("51121", "61004"), CLIENT));
    for (original, change) in [
        ("google.com/", "google.com:443/"),
        ("accounts.google.com", "accounts.google.com.host"),
        ("https:", "http:"),
        ("auth?", "auth/?"),
        ("auth?", "auth?extra=1&"),
        ("response_type=code", "response_type=token"),
        ("51121", "512"),
        ("51121", "051121"),
        ("51121", "65536"),
        ("127.0.0.1", "localhost"),
        ("oauth-callback", "oauth-callback%2F"),
        ("cclog", "other"),
        ("consent+select_account", "consent"),
        ("offline", "online"),
        ("state=", "state=#"),
        ("state=", "state=A"),
        ("S256", "plain"),
        ("1234-ui", "4567-ui"),
        ("client_id", "client_Id"),
    ] {
        assert!(valid.contains(original));
        assert!(
            !valid_address(&valid.replace(original, change), CLIENT),
            "{original}"
        );
    }
    assert!(!valid_address(
        &valid.replace(&"B".repeat(43), &"A".repeat(43)),
        CLIENT
    ));
    for extra in ["&client_id=x", "&", "?", "#authority", "&prompt=consent"] {
        assert!(!valid_address(&format!("{valid}{extra}"), CLIENT));
    }
}

#[test]
fn client_metadata_is_required_and_only_built_in_templates_work() {
    let now = Instant::now();
    for (key, value) in [
        ("google_pkce", json!(false)),
        ("managed_external", json!(true)),
        ("client_id", json!("test-.apps.googleusercontent.com")),
        ("client_id", json!("test.test.apps.googleusercontent.com")),
        ("client_id", json!("-test.apps.googleusercontent.com")),
        ("client_id", json!("test.apps.googleusercontent.com.evil")),
        ("transport", json!("responses")),
        ("auth_flow", json!("device_code")),
        ("origin", json!("custom")),
        ("base_url", json!("https://bad.invalid")),
        ("api_key_configured", json!(true)),
        ("auth_methods", json!([])),
    ] {
        let (mut panel, cmd) = Accounts::open(now);
        let mut snap = config(cmd["request_id"].as_str().unwrap(), true, 0);
        if snap["providers"][0].get(key).is_some() {
            snap["providers"][0][key] = value;
        } else {
            snap["oauth_by_provider"][ID][key] = value;
        }
        panel.receive(parse(snap, now).unwrap(), now);
        assert!(panel.status(Provider::Google).is_none(), "{key}");
        panel.review(Provider::Google, Action::Connect, now);
        assert!(panel.confirm(now).is_none());
    }
}

#[test]
fn start_cancel_and_enrollment_have_separate_one_use_consent() {
    let now = Instant::now();
    let mut panel = ready(now, false);
    panel.review(Provider::Google, Action::CheckGoogle, now);
    assert!(panel.confirm(now).is_none());
    panel.review(Provider::Google, Action::Connect, now);
    let Stage::Review(review) = &mut panel.stage else {
        panic!()
    };
    assert!(!review.allow_free_enrollment);
    review.allow_free_enrollment = true;
    assert!(panel.cancel(now).is_none());
    panel.review(Provider::Google, Action::Connect, now);
    let start = panel.confirm(now).unwrap();
    assert!(
        start
            == json!({"type":"cloud:oauth:start","provider":ID,"request_id":start["request_id"],"expected_revision":7,"expected_client_id":CLIENT,"allow_free_enrollment":false,"open_browser":false})
    );
    let id = start["request_id"].as_str().unwrap();
    assert!(panel.confirm(now).is_none());
    let stale = pending(&crate::accounts::nonce());
    assert!(panel.receive(parse(stale, now).unwrap(), now).is_none());
    assert!(matches!(
        &panel.stage,
        Stage::Waiting {
            verification: None,
            ..
        }
    ));
    panel.receive(parse(pending(id), now).unwrap(), now);
    assert!(matches!(&panel.stage,Stage::Waiting{verification:Some(v),..} if v.code.is_none()));
    assert_eq!(
        panel.tick(now + Duration::from_secs(601)).unwrap(),
        json!({"type":"cloud:oauth:cancel","provider":ID,"request_id":id})
    );
    assert!(panel.cancel(now).is_none());
}

#[test]
fn invalid_challenge_cancels_instead_of_showing_it() {
    let now = Instant::now();
    for (key, value) in [
        (
            "verification_url",
            json!(
                pending("x")["verification_url"]
                    .as_str()
                    .unwrap()
                    .replace("1234-ui", "1234-z")
            ),
        ),
        ("auth_flow", json!("device_code")),
        ("expires_in", json!(0)),
        ("expires_in", json!(601)),
        ("user_code", Value::Null),
    ] {
        let mut panel = ready(now, false);
        panel.review(Provider::Google, Action::Connect, now);
        let start = panel.confirm(now).unwrap();
        let mut invalid = pending(start["request_id"].as_str().unwrap());
        invalid[key] = value;
        let cmd = panel.receive(parse(invalid, now).unwrap(), now).unwrap();
        assert_eq!(cmd["type"], "cloud:oauth:cancel");
        assert_eq!(cmd["request_id"], start["request_id"]);
        assert!(matches!(panel.stage, Stage::Canceling { .. }));
    }
}

#[test]
fn signed_in_changes_use_current_revision_and_client_only() {
    let now = Instant::now();
    for (action, kind) in [
        (Action::CheckGoogle, "cloud:provider:check"),
        (Action::Disconnect, "cloud:oauth:disconnect"),
    ] {
        let mut panel = ready(now, true);
        panel.review(Provider::Google, action, now);
        panel.rows[Provider::Google as usize]
            .as_mut()
            .unwrap()
            .google_client = Some("new.apps.googleusercontent.com".into());
        assert_eq!(panel.confirm(now).unwrap()["type"], "config:get");
        let mut panel = ready(now, true);
        panel.review(Provider::Google, action, now);
        let cmd = panel.confirm(now).unwrap();
        assert!(
            cmd == json!({"type":kind,"request_id":cmd["request_id"],"provider":ID,"expected_client_id":CLIENT,"expected_revision":7})
        );
        assert!(panel.confirm(now).is_none());
    }
}

#[test]
fn uncertain_enrollment_requires_review_for_cancellations_and_errors() {
    let now = Instant::now();
    for interrupted in [false, true] {
        for event in ["cloud:oauth:cancelled", "cloud:oauth:error"] {
            let mut panel = ready(now, false);
            panel.review(Provider::Google, Action::Connect, now);
            let Stage::Review(review) = &mut panel.stage else {
                panic!()
            };
            review.allow_free_enrollment = true;
            let start = panel.confirm(now).unwrap();
            if interrupted {
                assert_eq!(panel.cancel(now).unwrap()["type"], "cloud:oauth:cancel");
            }
            let outcome = json!({"type":event,"provider":ID,"request_id":start["request_id"],
                "may_have_applied":true,"cancelled":true,"error":"private"});
            let refresh = panel
                .receive(parse(outcome.clone(), now).unwrap(), now)
                .unwrap();
            assert_eq!(refresh["type"], "config:get");
            assert_eq!(panel.notice, Some(UNCERTAIN));
            assert!(panel.receive(parse(outcome, now).unwrap(), now).is_none());
            assert!(panel.confirm(now).is_none());
            panel.receive(
                parse(
                    config(refresh["request_id"].as_str().unwrap(), false, 7),
                    now,
                )
                .unwrap(),
                now,
            );
            assert_eq!(panel.notice, Some(UNCERTAIN));
        }
    }
}
