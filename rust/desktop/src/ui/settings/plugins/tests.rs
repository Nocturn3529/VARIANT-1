use super::super::tests::render;
use super::*;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(25);
    d.active = "test".into();
    d.chats.entry("test".into()).or_default().loaded = true;
    d.plugin_review = true;
    d.web_search_choices = true;
    d.service_key_review = true;
    d
}

fn item() -> Value {
    json!({"package_id":"test.example","version":"1.2.3-alpha.1","package_digest":"a".repeat(64),
        "active_version":"1.0.0","active_digest":"b".repeat(64),"pins":2,"dev_mounts":1,"kinds":["skill","tool"]})
}

fn frame(cmd: &Value, operation: &str, result: Value) -> Value {
    json!({"type":"extension-v2:accepted","schema":"variant1.extension-command.v2","operation":operation,
        "request_id":cmd["request_id"],"chat_id":"test","result":result})
}

fn inventory() -> Value {
    json!({"schema":SCHEMA,"review_id":"2".repeat(32),"remaining_ms":120000,"items":[item()]})
}

fn opened(now: Instant) -> (Panel, Value) {
    let (mut p, cmd) = Panel::open(&deck(), now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"extension-v2:review","request_id":cmd["request_id"],"chat_id":"test"})
    );
    p.receive(&frame(&cmd, "review", inventory()), now);
    assert!(p.inventory.is_some() && p.selection.is_none());
    (p, cmd)
}

#[test]
fn review_requires_regular_main_capability_and_same_viewer() {
    let now = Instant::now();
    let mut d = deck();
    let (p, _) = opened(now);
    assert!(p.current(&d));
    d.active = "other".into();
    assert!(!p.current(&d));
    d.active = "test".into();
    d.online(26);
    assert!(!p.current(&d));
    d.plugin_review = false;
    assert!(Panel::open(&d, now).is_none());
    d.offline();
    assert!(!d.plugin_review);
}

#[test]
fn only_exact_installed_rows_from_one_fresh_inventory_can_be_decided() {
    for action in [Action::Enable, Action::Disable] {
        for approved in [false, true] {
            let now = Instant::now();
            let (mut p, read) = opened(now);
            assert!(p.decide(true, now).is_none());
            p.choose(0, action, now);
            let cmd = p.decide(approved, now).unwrap();
            assert_eq!(
                cmd,
                json!({"type":"extension-v2:confirm","request_id":cmd["request_id"],
                "chat_id":"test","review_id":"2".repeat(32),"item":item(),"action":action.name(),"approved":approved})
            );
            assert_ne!(cmd["request_id"], read["request_id"]);
            assert!(
                p.inventory.is_none()
                    && p.decide(approved, now).is_none()
                    && p.refresh(now).is_none()
            );
            let result = json!({"schema":SCHEMA,"review_id":cmd["review_id"],"item":item(),"action":action.name(),"changed":approved});
            p.receive(&frame(&cmd, "confirm", result), now);
            assert!(p.pending.is_none() && p.inventory.is_none());
            assert_eq!(p.notice.starts_with("No changes"), !approved);
            assert_ne!(p.notice, UNCONFIRMED);
            assert!(p.decide(true, now).is_none());
        }
    }
}

#[test]
fn no_actions_for_the_same_digest_or_an_already_disabled_package() {
    let mut row = item();
    row["active_version"] = row["version"].clone();
    row["active_digest"] = row["package_digest"].clone();
    assert!(!Action::Enable.offered(&row));
    assert!(Action::Disable.offered(&row));
    row["active_version"] = json!("");
    row["active_digest"] = json!("");
    assert!(Action::Enable.offered(&row) && Action::Disable.offered(&row));
    row["pins"] = json!(0);
    assert!(!Action::Disable.offered(&row));
}

#[test]
fn malformed_or_hidden_fields_can_never_be_echoed() {
    let now = Instant::now();
    let valid = |value: &Value| Review::parse(value, now, now).is_some();
    for (field, bad) in [
        ("version", json!("0.1")),
        ("version", json!("1.2.3+build")),
        ("version", json!("1.2.03")),
        ("version", json!("1.2.3-0.01")),
        ("version", json!("1.2.3-")),
        ("version", json!("1.2.3-x..y")),
        ("version", json!("18446744073709551616.0.0")),
        ("package_id", json!("A")),
        ("package_id", json!(".name")),
        ("package_id", json!("some/where")),
        ("package_digest", json!("A".repeat(64))),
        ("active_version", json!("")),
        ("active_digest", json!("")),
        ("kinds", json!(["tool", "skill"])),
        ("kinds", json!(["skill", "skill"])),
        ("kinds", json!(["bad\n"])),
        ("pins", json!(-1)),
        ("dev_mounts", json!(true)),
        ("source_path", json!("/fixture/private")),
    ] {
        let mut data = inventory();
        data["items"][0][field] = bad;
        assert!(!valid(&data), "{field}");
    }
    let mut data = inventory();
    data["items"] = json!([item(), item()]);
    assert!(!valid(&data));
    for (field, bad) in [
        ("remaining_ms", json!(0)),
        ("remaining_ms", json!(120001)),
        ("review_id", json!("A".repeat(32))),
        ("schema", json!("other")),
        ("items", json!(vec![item(); 501])),
    ] {
        let mut data = inventory();
        data[field] = bad;
        assert!(!valid(&data), "{field}");
    }
}

#[test]
fn wrong_or_lost_reply_never_becomes_approval_or_a_repeated_write() {
    let now = Instant::now();
    for (field, bad) in [
        ("/result/review_id", json!("3".repeat(32))),
        ("/result/item/pins", json!(3)),
        ("/result/action", json!("enable")),
        ("/result/changed", json!(false)),
        ("/operation", json!("review")),
        ("/chat_id", json!("other")),
        ("/type", json!("extension-v2:rejected")),
    ] {
        let (mut p, _) = opened(now);
        p.choose(0, Action::Disable, now);
        let cmd = p.decide(true, now).unwrap();
        let mut reply = frame(
            &cmd,
            "confirm",
            p.pending.as_ref().unwrap().receipt.clone().unwrap(),
        );
        *reply.pointer_mut(field).unwrap() = bad;
        p.receive(&reply, now);
        assert_eq!(p.notice, UNCONFIRMED);
        assert!(p.inventory.is_none() && p.decide(true, now).is_none());
    }
    let (mut p, old) = opened(now);
    p.choose(0, Action::Enable, now);
    let new = p.refresh(now).unwrap();
    p.receive(&frame(&old, "review", inventory()), now);
    assert!(p.pending.is_some() && p.inventory.is_none());
    p.receive(&frame(&new, "review", inventory()), now + LIMIT);
    assert_eq!(p.notice, UNAVAILABLE);
    let (mut p, _) = opened(now);
    p.choose(0, Action::Disable, now);
    assert!(p.decide(true, now + Duration::from_secs(120)).is_none());
    assert_eq!(p.notice, EXPIRED);
}

#[test]
fn compact_settings_list_and_review_show_scope_and_allow_decline() {
    let now = Instant::now();
    let d = deck();
    for owned in [true, false] {
        let (labels, cmd) = render(&Context::default(), None, 780., |ui| {
            ui.set_height(480.);
            navigation::sections(
                ui,
                Page::General,
                owned,
                &d,
                &mut sidebar::Manager::default(),
            );
            None
        });
        assert!(cmd.is_none());
        assert_eq!(labels.contains_key("Plugins"), owned);
        if owned {
            assert!(labels["Desktop control"].y + 11. <= 480.);
        }
    }
    let (mut p, _) = opened(now);
    let (labels, cmd) = render(&Context::default(), None, 550., |ui| {
        p.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(
        cmd.is_none()
            && labels.contains_key("Review switch…")
            && labels.contains_key("Review disable…")
    );
    p.choose(0, Action::Disable, now);
    let (labels, cmd) = render(&Context::default(), None, 550., |ui| {
        p.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(
        cmd.is_none()
            && labels.contains_key("Back")
            && labels.contains_key("Disable and clear pins")
    );
    assert!(labels.keys().any(|s| s.contains("2 chat pins")));
    assert!(labels.contains_key(&"a".repeat(64)) && labels.contains_key(&"b".repeat(64)));
}

#[test]
fn a_hidden_plugin_change_matches_the_exact_ack_once_or_expires() {
    let now = Instant::now();
    for mode in ["success", "timeout", "mismatch", "detached"] {
        let (mut panel, _) = opened(now);
        let mut d = deck();
        panel.choose(0, Action::Enable, now);
        let command = panel.decide(true, now).unwrap();
        let mut settings = Settings {
            open: true,
            plugins: Some(Box::new(panel)),
            ..Default::default()
        };
        assert!(settings.saving());
        let mut receipts = Receipts::default();
        receipts.leave(&mut settings, &mut d, now);
        settings.toggle();
        assert!(!settings.open && receipts.waiting(Page::Plugins));
        let mut result = json!({"schema":SCHEMA,"review_id":command["review_id"],"item":item(),
                                "action":Action::Enable.name(),"changed":true});
        let reply = frame(&command, "confirm", result.clone());
        let mut stale = reply.clone();
        stale["request_id"] = "earlier".into();
        receipts.poll(&mut d, Some(&stale), now, false);
        assert!(receipts.pending());
        match mode {
            "mismatch" => {
                result["changed"] = false.into();
                receipts.poll(
                    &mut d,
                    Some(&frame(&command, "confirm", result)),
                    now,
                    false,
                );
            }
            "timeout" => receipts.poll(&mut d, None, now + LIMIT, false),
            _ => receipts.poll(&mut d, Some(&reply), now, mode == "detached"),
        }
        assert!(!receipts.pending());
        assert_eq!(
            d.notice.contains("Plugin enabled"),
            mode == "success",
            "{}",
            d.notice
        );
        assert_eq!(d.notice.contains("unconfirmed"), mode != "success");
        d.notice.clear();
        receipts.poll(&mut d, Some(&reply), now + LIMIT, false);
        assert!(d.notice.is_empty());
    }
}

#[test]
fn local_filter_uses_only_public_plugin_metadata_and_cannot_activate_a_row() {
    let now = Instant::now();
    let (mut panel, _) = opened(now);
    for (term, found) in [
        ("skill", true),
        ("1.2.3", true),
        ("EXAMPLE", true),
        ("aaaaaaaa", false),
    ] {
        panel.filter = term.into();
        let (labels, command) = render(&Context::default(), None, 520., |ui| {
            panel.draw(ui, &mut sidebar::Manager::default(), now)
        });
        assert!(command.is_none() && panel.selection.is_none() && panel.pending.is_none());
        assert_eq!(labels.contains_key("Review switch…"), found);
    }
}
