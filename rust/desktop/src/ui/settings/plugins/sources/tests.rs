use super::super::super::tests::render;
use super::*;

fn envelope(cmd: &Value, result: Value) -> Value {
    json!({"type":"extension-v2:accepted","schema":"variant1.extension-command.v2",
        "request_id":cmd["request_id"],"operation":cmd["type"].as_str().unwrap().strip_prefix("extension-v2:").unwrap(),
        "chat_id":"test","result":result})
}

fn opened(now: Instant, capability: Value) -> Panel {
    let mut d = Deck::default();
    d.online(25);
    d.active = "test".into();
    d.chats.entry("test".into()).or_default().loaded = true;
    d.plugin_review = true;
    let (mut p, cmd) = Panel::open(&d, now).unwrap();
    assert_eq!(cmd["type"], "extension-v2:review");
    let inventory = json!({"schema":review::SCHEMA,"source_review":capability,"review_id":"4".repeat(32),"remaining_ms":120_000,"items":[]});
    p.receive(&envelope(&cmd, inventory), now);
    assert!(p.pending.is_none());
    p
}

fn data() -> Value {
    json!({"schema":SCHEMA,"review_id":"1".repeat(32),"remaining_ms":120_000,"skipped":1,"unchanged":2,"items":[
        {"folder":"Example 2","package_id":"fixture.test","version":"2.0.0","package_digest":"a".repeat(64),
        "active_version":"1.0.0","active_digest":"b".repeat(64),"files":3,"bytes":1000,"kinds":["skill"]}]})
}

fn inspected(now: Instant) -> Panel {
    let mut p = opened(now, json!(true));
    let cmd = p.inspect(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"extension-v2:sources","chat_id":"test","request_id":cmd["request_id"]})
    );
    assert!(p.inventory.is_none() && p.inspect(now).is_none());
    p.receive(&envelope(&cmd, data()), now);
    assert!(p.inventory.as_ref().unwrap().sources.is_some());
    p
}

#[test]
fn plugin_folder_inspection_is_explicit_and_gated() {
    let now = Instant::now();
    for cap in [json!(false), json!(null), json!(1), json!("true")] {
        assert!(opened(now, cap).inspect(now).is_none());
    }
    let mut p = opened(now, json!(true));
    let (labels, cmd) = render(&Context::default(), None, 550., |ui| {
        p.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(cmd.is_none() && labels.contains_key("Inspect folder"));
    assert!(p.inspect(now + Duration::from_secs(120)).is_none());
    let mut p = inspected(now);
    for action in [Action::Enable, Action::Disable] {
        p.choose(0, action, now);
        assert!(p.selection.is_none());
    }
    let (labels, cmd) = render(&Context::default(), None, 550., |ui| {
        p.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(
        cmd.is_none()
            && labels.contains_key("Review install…")
            && !labels.contains_key("Review switch…")
    );
}

#[test]
fn installation_echoes_one_item_without_activation_or_reuse() {
    let now = Instant::now();
    for approved in [false, true] {
        let mut p = inspected(now);
        p.choose(0, Action::Install, now);
        let cmd = p.decide(approved, now).unwrap();
        let d = data();
        assert_eq!(
            cmd,
            json!({"type":"extension-v2:install-reviewed","chat_id":"test","request_id":cmd["request_id"],
            "approved":approved,"item":d["items"][0],"review_id":d["review_id"]})
        );
        assert!(p.decide(approved, now).is_none());
        let receipt = json!({"schema":SCHEMA,"changed":approved,"activated":false,"item":d["items"][0],"review_id":d["review_id"]});
        p.receive(&envelope(&cmd, receipt), now);
        assert!(p.pending.is_none() && p.inventory.is_none());
        assert_eq!(p.notice.starts_with("Plugin installed"), approved);
        assert_eq!(p.notice.starts_with("No changes"), !approved);
        assert!(p.inspect(now).is_none());
    }
    let mut p = inspected(now);
    p.choose(0, Action::Install, now);
    let cmd = p.decide(true, now).unwrap();
    let mut result = p.pending.as_ref().unwrap().receipt.clone().unwrap();
    result["activated"] = json!(true);
    p.receive(&envelope(&cmd, result), now);
    assert_eq!(p.notice, UNCONFIRMED);
}

#[test]
fn stale_inventory_wrong_operation_and_tampered_candidates_are_rejected() {
    let now = Instant::now();
    let mut p = opened(now, json!(true));
    let cmd = p.inspect(now).unwrap();
    let mut wrong = envelope(&cmd, data());
    wrong["operation"] = json!("review");
    p.receive(&wrong, now);
    assert!(p.inventory.is_none());
    let mut p = inspected(now);
    p.choose(0, Action::Install, now);
    assert_eq!(p.refresh(now).unwrap()["type"], "extension-v2:review");
    assert!(p.decide(true, now).is_none());
    let valid = |d: &Value| Review::parse(d, now, now).is_some();
    for field in [
        "../foo", "a/b", "a\\b", "a.", " Bad", "name ", "a\nb", ".", "..", "-flag", "⛔",
    ] {
        let mut candidate = data();
        candidate["items"][0]["folder"] = json!(field);
        assert!(!valid(&candidate));
    }
    for (field, bad) in [
        ("files", json!(4097)),
        ("bytes", json!(0)),
        ("bytes", json!(67_108_865)),
        ("folder", json!("a".repeat(129))),
        ("extra", json!(false)),
        ("active_version", json!("2.0.0")),
    ] {
        let mut candidate = data();
        candidate["items"][0][field] = bad;
        assert!(!valid(&candidate));
    }
    let mut d = data();
    d["skipped"] = json!(u64::MAX);
    assert!(!valid(&d));
    let mut d = data();
    let mut other = d["items"][0].clone();
    other["package_id"] = json!("other.test");
    d["items"].as_array_mut().unwrap().push(other);
    assert!(!valid(&d));
    d["items"][1]["folder"] = json!("Different");
    assert!(valid(&d));
    d["items"][1]["bytes"] = json!(67_108_864);
    assert!(!valid(&d));
}
