use super::*;
use crate::ui::settings::tests::render;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(1);
    d.active = "owner".into();
    d.chats.entry(d.active.clone()).or_default().loaded = true;
    d.usage_summary = true;
    d
}

fn result(cmd: &Value) -> Value {
    let start = match cmd["days"].as_u64().unwrap() {
        1 => "2024-03-01",
        7 => "2024-02-24",
        30 => "2024-02-01",
        _ => unreachable!(),
    };
    let mut value = cmd.clone();
    value["ok"] = json!(true);
    value["result"] = json!({
        "schema":"variant1.usage-summary.v1","start":start,"end":"2024-03-01",
        "totals":{"requests":8,"successful_requests":5,"failed_requests":1,"cancelled_requests":2,
           "local_requests":3,"cloud_requests":5,"tokens":1240,"cost_status":"partial","cost_usd":0},
        "ledger_available":true,"aggregate_incomplete":false,"ledger_failures":0,
        "recent":[{"route":"cloud","category":"compaction","outcome":"pending","total_tokens":null,"images":1}]
    });
    value
}

#[test]
fn usage_requires_an_explicit_view_and_keeps_only_the_current_main_session() {
    let now = Instant::now();
    let mut d = deck();
    d.usage_summary = false;
    assert!(Panel::open(&d, now).is_none());
    d.usage_summary = true;
    let (mut panel, cmd) = Panel::open(&d, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":TYPE,"request_id":cmd["request_id"],"session_id":"owner","days":1})
    );
    assert!(panel.current(&d));
    assert!(panel.request(7, now).is_none());
    panel.receive(&result(&cmd), now);
    assert!(panel.report.is_some());
    assert!(panel.request(90, now).is_none());
    let next = panel.request(30, now).unwrap();
    assert_ne!(next["request_id"], cmd["request_id"]);
    assert!(panel.report.is_none());
    panel.receive(&result(&cmd), now);
    assert!(panel.pending.is_some());
    panel.receive(&result(&next), now);
    assert!(panel.report.is_some());
    d.chats.get_mut("owner").unwrap().history_unavailable = true;
    assert!(!panel.current(&d));
    d.chats.get_mut("owner").unwrap().history_unavailable = false;
    d.epoch += 1;
    assert!(!panel.current(&d));
    d.epoch -= 1;
    d.active = "other".into();
    d.chats.entry(d.active.clone()).or_default().loaded = true;
    assert!(!panel.current(&d));
    d.offline();
    assert!(!d.usage_summary);
    let mut settings = Settings {
        usage: Some(Box::new(panel)),
        ..Default::default()
    };
    assert_eq!(settings.page(), Page::Usage);
    settings.disconnect();
    assert!(settings.usage.is_none());
}

#[test]
fn stale_or_failed_reads_never_show_a_previous_report_or_retry() {
    let now = Instant::now();
    for (key, value) in [
        ("type", json!("other")),
        ("ok", json!(false)),
        ("error", json!("unconfirmed")),
        ("session_id", json!("other")),
        ("days", json!(7)),
    ] {
        let (mut p, cmd) = Panel::open(&deck(), now).unwrap();
        let mut reply = result(&cmd);
        reply[key] = value;
        p.receive(&reply, now);
        p.receive(&result(&cmd), now);
        assert!(p.report.is_none() && p.pending.is_none(), "{key}");
        let fresh = p.request(1, now).unwrap();
        assert!(!p.failed(&cmd) && p.failed(&fresh));
        assert!(p.report.is_none() && p.pending.is_none());
    }
    let (mut p, cmd) = Panel::open(&deck(), now).unwrap();
    p.receive(&result(&cmd), now + TIMEOUT);
    assert!(p.report.is_none() && p.pending.is_none());
    let (_, command) = render(&Context::default(), None, 340., |ui| {
        p.draw(ui, now + TIMEOUT)
    });
    assert!(command.is_none());
}

#[test]
fn dates_counts_categories_and_amounts_must_match_the_requested_range() {
    let base = result(&json!({"days":7}))["result"].clone();
    let parse = |v: &Value| report::Report::parse(v, 7).is_some();
    assert!(parse(&base));
    for (path, bad) in [
        ("/start", json!("2024-02-23")),
        ("/start", json!("２０２４-02-24")),
        ("/end", json!("2024-02-30")),
        ("/schema", json!("unknown")),
        ("/totals/failed_requests", json!(u64::MAX)),
        ("/totals/cloud_requests", json!(2)),
        ("/totals/cost_usd", json!(-0.1)),
        ("/totals/cost_usd", Value::Null),
        ("/totals/cost_status", json!("unavailable")),
        ("/recent/0/route", json!("private")),
        ("/recent/0/outcome", json!("done")),
        ("/recent/0/category", json!("other")),
        ("/recent/0/images", json!(-1)),
        ("/recent", Value::Array(vec![base["recent"][0].clone(); 33])),
    ] {
        let mut bad_report = base.clone();
        *bad_report.pointer_mut(path).unwrap() = bad;
        assert!(!parse(&bad_report), "{path}");
    }
    for (path, key) in [("/totals", "cost_usd"), ("/recent/0", "total_tokens")] {
        let mut v = base.clone();
        v.pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(!parse(&v));
    }
    let mut v = base;
    v["recent"][0]["prompt"] = json!("never show");
    assert!(!parse(&v));
}

#[test]
fn incomplete_profile_totals_and_unknown_request_counts_are_visible() {
    let now = Instant::now();
    for (price, amount, label) in [
        ("unavailable", Value::Null, "Unavailable"),
        ("exact", json!(0), "0.00 USD (exact)"),
        ("partial", json!(0), "0.00 USD (partial)"),
        ("estimated", json!(0.0000005), "5.00000e-7 USD (estimated)"),
    ] {
        for width in [355., 590.] {
            let (mut panel, cmd) = Panel::open(&deck(), now).unwrap();
            let mut msg = result(&cmd);
            msg["result"]["totals"]["cost_status"] = json!(price);
            msg["result"]["totals"]["cost_usd"] = amount.clone();
            msg["result"]["ledger_available"] = json!(false);
            msg["result"]["ledger_failures"] = json!(1);
            msg["result"]["aggregate_incomplete"] = json!(true);
            panel.receive(&msg, now);
            let ctx = Context::default();
            let mut draw = |hit| render(&ctx, hit, width, |ui| panel.draw(ui, now));
            let (labels, no_read) = draw(None);
            assert!(no_read.is_none());
            for text in [
                label,
                "Profile totals",
                "Recent requests in this chat",
                "2024-03-01 UTC",
                "pending",
            ] {
                assert!(labels.contains_key(text), "{text}");
            }
            for text in [
                "A dash",
                "The request ledger",
                "Some totals",
                "Profile ledger failures",
            ] {
                assert!(labels.keys().any(|s| s.starts_with(text)), "{text}");
            }
            assert_eq!(
                labels
                    .keys()
                    .any(|s| s.starts_with("Some requests have no price")),
                price == "partial"
            );
            let (_, request) = draw(Some(labels["7 days"]));
            assert_eq!(request.unwrap()["days"], 7);
        }
    }
}
