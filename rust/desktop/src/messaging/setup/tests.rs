use super::*;
use crate::messaging::{Tab, tests::snapshot};

fn read(cmd: &Value, discord: bool, stored: bool) -> Value {
    let mut msg = snapshot(cmd);
    let name = if discord { "discord" } else { "telegram" };
    let row = &mut msg["adapters"][0];
    row["id"] = name.into();
    row["credential_required"] = true.into();
    row["credential_configured"] = stored.into();
    row["configured"] = stored.into();
    row["running"] = false.into();
    row["config"]["allowed_conversations"] = if discord {
        json!(["98"])
    } else {
        json!(["-713"])
    };
    let mut changes = vec![
        json!({"adapter":name,"operation":"access","configured":stored,"guard":"f".repeat(64)}),
        json!({"adapter":name,"operation":"set_token","configured":stored,"guard":"e".repeat(64)}),
    ];
    if stored {
        changes.push(json!({"adapter":name,"operation":"clear_token","configured":true,"guard":"d".repeat(64)}));
    }
    msg["setup_review"] = json!({"schema":"variant1.messaging-setup.v1","activation":"separate","remaining_ms":60000,"changes":changes});
    msg
}

fn open(now: Instant, discord: bool, stored: bool, index: usize) -> Box<Panel> {
    let (mut p, cmd) = Panel::open(1, now).unwrap();
    p.receive(1, &read(&cmd, discord, stored), now);
    assert!(
        p.act(1, Action::Setup(index), now).is_none() && p.setup.as_ref().unwrap().form.is_none()
    );
    p.act(1, Action::Tab(Tab::Setup), now);
    assert!(p.act(1, Action::Setup(index), now).is_none());
    assert!(p.setup.as_ref().unwrap().form.is_some());
    p
}
fn editing(p: &mut Panel) -> &mut Form {
    p.setup.as_mut().unwrap().form.as_mut().unwrap()
}

fn reply(cmd: &Value) -> Value {
    let stored = match cmd["operation"].as_str().unwrap() {
        "set_token" => true,
        "clear_token" => false,
        _ => cmd["configured"] == true,
    };
    let mut msg = read(cmd, cmd["adapter"] == "discord", stored);
    for key in ["setup_review", "pairing_guard"] {
        msg.as_object_mut().unwrap().remove(key);
    }
    msg["setup_saved"] =
        json!({"adapter":cmd["adapter"],"operation":cmd["operation"],"configured":stored});
    if cmd["operation"] == "access" {
        msg["adapters"][0]["config"] = cmd["access"].clone();
    }
    msg
}

#[test]
fn sender_review_distinguishes_telegram_rooms_and_discord_server_mentions() {
    let now = Instant::now();
    for discord in [false, true] {
        let mut p = open(now, discord, false, 0);
        let form = editing(&mut p);
        form.users = "7, 8\n9".into();
        form.prefix = "ask!".into();
        form.mentions = true;
        assert!(p.act(1, Action::Confirm, now).is_none());
        assert!(p.act(1, Action::ReviewSetup, now).is_none());
        let cmd = p.act(1, Action::Confirm, now).unwrap();
        let mut access = json!({"prefix":"ask!","allowed_users":["7","8","9"],"allowed_conversations":[if discord{"98"}else{"-713"}]});
        if discord {
            access["mention_only"] = true.into();
        }
        assert_eq!(
            cmd,
            json!({"type":"messaging:setup:save","client_request_id":cmd["client_request_id"],"adapter":if discord{"discord"}else{"telegram"},"confirmed":true,"operation":"access","configured":false,"expected_setup_guard":"f".repeat(64),"access":access})
        );
        assert!(p.setup.is_none() && !p.editable() && p.changes().next().is_none());
        p.receive(1, &reply(&cmd), now);
        assert!(p.notice.starts_with("Setup saved") && !p.editable());
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}

#[test]
fn canonical_ids_and_visible_prefixes_only() {
    for ids_string in [
        "1,1",
        "-1",
        "12.2",
        "0",
        "100,",
        "1,,2",
        "01",
        "+2",
        "18446744073709551616",
        "x",
    ] {
        assert!(ids(ids_string, false, true).is_none());
        assert!(ids(ids_string, true, false).is_none());
    }
    assert!(ids("-9223372036854775808", true, true).is_some());
    assert!(ids("9223372036854775808", true, true).is_none());
    assert!(ids("18446744073709551615", false, false).is_some());
    assert!(
        ids(
            &(1..=129)
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(","),
            true,
            false
        )
        .is_none()
    );
    let now = Instant::now();
    let mut p = open(now, false, false, 0);
    for invalid in [
        "a\nb".into(),
        " leading".into(),
        " ".into(),
        "x\u{202e}".into(),
        "é".repeat(65),
    ] {
        editing(&mut p).prefix = invalid;
        p.act(1, Action::ReviewSetup, now);
        assert!(!editing(&mut p).reviewed);
    }
}

#[test]
fn token_save_and_clear_are_distinct_and_do_not_reuse_a_guard() {
    let now = Instant::now();
    for (stored, index) in [(false, 1), (true, 1), (true, 2)] {
        let mut p = open(now, true, stored, index);
        if index == 1 {
            for invalid in ["".into(), "a b".into(), "x".repeat(4097), "foo!".into()] {
                *editing(&mut p).token = invalid;
                p.act(1, Action::ReviewSetup, now);
                assert!(!editing(&mut p).reviewed);
            }
            *editing(&mut p).token = "fake.1:token".into();
            assert!(p.act(1, Action::Confirm, now).is_none());
            p.act(1, Action::ReviewSetup, now);
        }
        let cmd = p.act(1, Action::Confirm, now).unwrap();
        let mut expected = json!({"type":"messaging:setup:save","client_request_id":cmd["client_request_id"],
            "confirmed":true,"adapter":"discord","operation":if index==1{"set_token"}else{"clear_token"},
            "configured":stored,"expected_setup_guard":if index==1{"e".repeat(64)}else{"d".repeat(64)}});
        if index == 1 {
            expected["value"] = "fake.1:token".into();
        }
        assert_eq!(cmd, expected);
        assert!(p.setup.is_none() && p.act(1, Action::Confirm, now).is_none());
        p.receive(1, &reply(&cmd), now);
        assert!(p.notice.starts_with("Setup saved") && !p.editable() && p.setup.is_none());
    }
}

#[test]
fn stale_or_ambiguous_changes_are_not_offered() {
    let now = Instant::now();
    for (path, bad) in [
        ("/adapters/0/running", json!(true)),
        ("/adapters/0/connected", json!(true)),
        ("/adapters/0/credential_configured", json!(true)),
        ("/adapters/0/credential_required", json!(false)),
        ("/setup_review/remaining_ms", json!(0)),
        ("/setup_review/activation", json!("auto")),
        ("/setup_review/changes/1/operation", json!("clear_token")),
        ("/setup_review/changes/0/adapter", json!("other")),
        ("/setup_review/changes/0/guard", json!("e".repeat(64))),
        ("/setup_review/changes/0/guard", json!("a".repeat(64))),
    ] {
        let (mut p, cmd) = Panel::open(1, now).unwrap();
        let mut msg = read(&cmd, false, false);
        *msg.pointer_mut(path).unwrap() = bad;
        p.receive(1, &msg, now);
        assert!(p.setup.is_none(), "{path}");
    }
}

#[test]
fn back_refresh_expiry_or_socket_loss_drops_token_draft() {
    let now = Instant::now();
    for reason in ["cancel", "refresh", "expired", "offline", "changed"] {
        let mut p = open(now, false, false, 1);
        editing(&mut p).token.push_str("synthetic");
        p.act(1, Action::ReviewSetup, now);
        match reason {
            "cancel" => {
                p.act(1, Action::Cancel, now);
            }
            "refresh" => {
                p.act(1, Action::Refresh, now);
            }
            "expired" => p.tick(1, now + Duration::from_secs(60)),
            "offline" => p.tick(0, now),
            _ => p.receive(
                1,
                &json!({"type":"messaging:gateway","config_error":""}),
                now,
            ),
        }
        assert!(p.setup.as_ref().is_none_or(|s| s.form.is_none()));
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}

#[test]
fn setup_ack_must_match_the_actual_saved_settings() {
    let now = Instant::now();
    for field in ["missing", "saved", "config", "new", "error"] {
        let mut p = open(now, true, false, 0);
        p.act(1, Action::ReviewSetup, now);
        let cmd = p.act(1, Action::Confirm, now).unwrap();
        let mut ack = reply(&cmd);
        match field {
            "missing" => ack["setup_saved"] = Value::Null,
            "saved" => ack["setup_saved"]["configured"] = true.into(),
            "config" => ack["adapters"][0]["config"]["prefix"] = "wrong".into(),
            "new" => ack["pairing_guard"] = "f".repeat(64).into(),
            _ => ack["type"] = "messaging:error".into(),
        }
        p.receive(1, &ack, now);
        assert!(p.data.is_none() && p.notice == super::super::UNKNOWN);
    }
}

#[test]
fn telegram_poll_must_be_explicitly_reviewed_in_range_and_confirmed_by_the_snapshot() {
    let now = Instant::now();
    for match_value in [true, false] {
        let (mut p, cmd) = Panel::open(1, now).unwrap();
        let mut start = read(&cmd, false, false);
        let row = &mut start["adapters"][0];
        row["config"]["poll_timeout"] = json!(28);
        row["setup_schema"] = json!({"fields":[{"kind":"Poll","label":"Long-poll timeout","placeholder":"25","advanced":true,"required":false}],"guide":false});
        p.receive(1, &start, now);
        p.act(1, Action::Tab(Tab::Setup), now);
        p.act(1, Action::Setup(0), now);
        assert_eq!(editing(&mut p).poll, Some(28));
        for n in [4, 51, 255] {
            editing(&mut p).poll = Some(n);
            p.act(1, Action::ReviewSetup, now);
            assert!(!editing(&mut p).reviewed);
        }
        editing(&mut p).poll = Some(42);
        p.act(1, Action::ReviewSetup, now);
        let save = p.act(1, Action::Confirm, now).unwrap();
        assert_eq!(save["access"]["poll_timeout"], 42);
        let mut ack = reply(&save);
        if !match_value {
            ack["adapters"][0]["config"]["poll_timeout"] = json!(25);
        }
        p.receive(1, &ack, now);
        assert_eq!(p.notice.starts_with("Setup saved"), match_value);
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}
