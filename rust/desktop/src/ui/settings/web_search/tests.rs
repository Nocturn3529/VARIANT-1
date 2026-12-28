use super::super::tests::render;
use super::*;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(7);
    d.active = "chat-a".into();
    d.web_search_choices = true;
    d
}

pub(super) fn response(request: &Value) -> Value {
    let rows:Vec<_>=PROVIDERS.iter().map(|&(id,_)|{
        let (access,origins)=match id{
            "disabled"=>("disabled",json!([])),
            "variant1"=>("anonymous",json!(["https://a.invalid","https://b.invalid"])),
            "searxng"=>("anonymous",json!(["http://127.0.0.1:8123"])),
            "exa"=>("saved",json!(["https://provider.invalid"])),
            _=>("unavailable",json!([]))
        };
        json!({"provider":id,"managed":id=="searxng","autostart":id=="searxng","access":access,"origins":origins})
    }).collect();
    json!({"type":"web_search:choices","operation":"get","schema":SCHEMA,"ok":true,"request_id":request["request_id"],
        "choices":rows,"review_id":"e".repeat(64),"provider":"variant1","expires_in_ms":120000})
}

fn loaded(now: Instant) -> Panel {
    let (mut panel, read) = Panel::open(&deck(), now).unwrap();
    assert_eq!(
        read,
        json!({"type":"web_search:choices:get","request_id":read["request_id"]})
    );
    let mut data = response(&read);
    data["choices"].as_array_mut().unwrap().reverse();
    panel.receive(&data, now);
    assert_eq!(panel.active, Some(1));
    panel
}

pub(super) fn ack(request: &Value) -> Value {
    json!({"type":"web_search:choices","operation":"select","schema":SCHEMA,"ok":true,"request_id":request["request_id"],
        "review_id":request["review_id"],"provider":request["provider"]})
}

#[test]
fn requires_current_main_capability_and_expires_on_navigation_or_change() {
    let now = Instant::now();
    let mut d = deck();
    d.web_search_choices = false;
    assert!(Panel::open(&d, now).is_none());
    let mut panel = loaded(now);
    assert!(panel.current(&deck()) && !panel.current(&d));
    d.web_search_choices = true;
    d.active = "chat-b".into();
    assert!(!panel.current(&d));
    d.active = "chat-a".into();
    d.epoch = 8;
    assert!(!panel.current(&d));
    d.offline();
    assert!(!d.web_search_choices);
    panel.review(0, now);
    let mut settings = Settings {
        open: true,
        search: Some(Box::new(panel)),
        ..Default::default()
    };
    settings.search_changed();
    assert!(
        settings
            .search
            .as_mut()
            .unwrap()
            .decide(true, now)
            .is_none()
    );
    settings.disconnect();
    assert!(settings.search.is_none());
}

#[test]
fn website_credentials_paths_noncanonical_hosts_and_unsupported_choices_block_selection() {
    let now = Instant::now();

    for invalid in [
        "https://a.invalid/",
        "https://a.invalid:443",
        "https://A.invalid",
        "https://u:p@a.invalid",
        "ftp://a.invalid",
        "https://a.invalid?q=1",
        "https://a.invalid/%E2",
        "file:///tmp",
        "data:,bad",
        "https://a.invalid#bad",
        "http://a.invalid\n",
        "https://a.invalid\u{202e}",
    ] {
        assert!(!origin(invalid), "{invalid}");
    }
    for (key, bad) in [
        ("/schema", json!("variant1.search-choices.v2")),
        ("/review_id", json!("A".repeat(64))),
        ("/operation", json!("select")),
        ("/expires_in_ms", json!(120001)),
        ("/provider", json!("other")),
        ("/choices/1/origins", json!(["https://a.invalid/x"])),
        ("/choices/0/origins", json!(["https://a.invalid"])),
        ("/choices/7/provider", json!("exa")),
        ("/choices/3/managed", json!(false)),
        ("/choices/1/autostart", json!(true)),
        ("/choices/5/access", json!("disabled")),
        ("/choices/2/access", json!("anonymous")),
        (
            "/choices/3/origins",
            json!([
                "https://a.invalid",
                "https://b.invalid",
                "https://c.invalid"
            ]),
        ),
        ("/choices/1/provider", json!("unknown")),
    ] {
        let (mut panel, read) = Panel::open(&deck(), now).unwrap();
        let mut data = response(&read);
        *data.pointer_mut(key).unwrap() = bad;
        panel.receive(&data, now);
        assert!(panel.list.is_none() && panel.notice.is_some(), "{key}");
        assert!(panel.decide(true, now).is_none());
    }
}

#[test]
fn only_an_explicit_available_change_consumes_the_proof_and_matches_its_receipt() {
    let now = Instant::now();
    let (mut panel, read) = Panel::open(&deck(), now).unwrap();
    let mut reply = response(&read);
    reply["request_id"] = "stale".into();
    panel.receive(&reply, now);
    assert!(panel.pending.is_some() && panel.list.is_none());
    panel.receive(&response(&read), now);
    for index in [1, 2, 50] {
        panel.review(index, now);
        assert!(panel.chosen.is_none());
    }
    panel.review(5, now);
    assert!(panel.refresh(now).is_none());
    panel.review(0, now);
    assert_eq!(panel.chosen, Some(5));
    let action = panel.decide(true, now).unwrap();
    assert_ne!(read["request_id"], action["request_id"]);
    assert_eq!(
        action,
        json!({"type":"web_search:choices:select","request_id":action["request_id"],"provider":"exa","confirmed":true,"review_id":"e".repeat(64)})
    );
    assert!(panel.list.is_none() && panel.decide(true, now).is_none());
    panel.receive(&ack(&action), now);
    assert_eq!(panel.active, Some(5));
    assert!(panel.list.is_none() && panel.chosen.is_none());
    panel.review(0, now);
    assert!(panel.decide(true, now).is_none());
    let read2 = panel.refresh(now).unwrap();
    assert_ne!(read2["request_id"], read["request_id"]);
}

#[test]
fn timeout_rejection_and_changed_proof_require_a_manual_read() {
    let now = Instant::now();
    let mut panel = loaded(now);
    panel.review(3, now);
    assert!(panel.decide(true, now + Duration::from_secs(120)).is_none());
    for (key, value) in [
        ("provider", json!("variant1")),
        ("review_id", json!("a".repeat(64))),
        ("ok", json!(false)),
        ("operation", json!("get")),
    ] {
        let mut panel = loaded(now);
        panel.review(0, now);
        let request = panel.decide(true, now).unwrap();
        let mut rejected = ack(&request);
        rejected[key] = value;
        panel.receive(&rejected, now);
        panel.receive(&ack(&request), now);
        assert!(
            panel.active.is_none() && panel.list.is_none() && panel.notice == Some(UNCONFIRMED)
        );
    }
    let mut panel = loaded(now);
    panel.review(0, now);
    let request = panel.decide(true, now).unwrap();
    panel.receive(&ack(&request), now + Duration::from_secs(20));
    assert!(panel.active.is_none() && panel.decide(true, now).is_none());
}

#[test]
fn settings_show_exact_destinations_saved_access_and_managed_startup_before_confirmation() {
    let now = Instant::now();
    for width in [280., 550.] {
        let ctx = Context::default();
        let mut panel = loaded(now);
        let draw = |panel: &mut Panel, hit| {
            render(&ctx, hit, width, |ui| {
                panel.draw(ui, &mut sidebar::Manager::default(), now)
            })
        };
        let (labels, idle) = draw(&mut panel, None);
        assert!(idle.is_none());
        assert!(
            labels.contains_key("https://a.invalid") && labels.contains_key("https://b.invalid")
        );
        assert!(draw(&mut panel, Some(labels["Disable…"])).1.is_none());
        let (labels, none) = draw(&mut panel, None);
        assert!(none.is_none());
        assert!(labels.contains_key("Disable web search"));
        assert!(draw(&mut panel, Some(labels["Cancel"])).1.is_none());
        assert!(panel.chosen.is_none());
        for (index, origin, warning) in [
            (5, "https://provider.invalid", "saved search key"),
            (3, "http://127.0.0.1:8123", "automatically"),
        ] {
            panel.review(index, now);
            let (labels, none) = draw(&mut panel, None);
            assert!(none.is_none());
            assert!(labels.contains_key(origin));
            assert!(labels.keys().any(|k| k.contains(warning)));
            assert!(labels.keys().any(|k| k.contains("cancels any searches")));
            assert!(!labels.keys().any(|k| k.contains(&"e".repeat(64))));
            if index == 3 {
                let request = draw(&mut panel, Some(labels["Use provider"])).1.unwrap();
                assert_eq!(request["provider"], "searxng");
            } else {
                assert!(panel.decide(false, now).is_none());
            }
        }
    }
}

#[test]
fn changing_pages_keeps_the_search_decision_without_reissuing_it() {
    let now = Instant::now();
    for case in ["accepted", "expired", "reconnected"] {
        let mut p = loaded(now);
        let mut d = deck();
        p.review(0, now);
        let cmd = p.decide(true, now).unwrap();
        let mut settings = Settings {
            open: true,
            search: Some(Box::new(p)),
            ..Default::default()
        };
        assert!(settings.saving());
        let mut receipts = Receipts::default();
        receipts.leave(&mut settings, &mut d, now);
        settings.guide = true;
        assert!(
            settings.open && settings.page() == Page::Guide && receipts.waiting(Page::WebSearch)
        );
        let reply = ack(&cmd);
        let mut stale = reply.clone();
        stale["request_id"] = "wrong".into();
        receipts.poll(&mut d, Some(&stale), now, false);
        assert!(receipts.pending());
        if case == "reconnected" {
            d.online(8);
        }
        let time = if case == "expired" {
            now + Duration::from_secs(20)
        } else {
            now
        };
        receipts.poll(&mut d, Some(&reply), time, false);
        assert!(!receipts.pending());
        assert!(!d.notice.is_empty());
        assert_eq!(
            d.notice.contains("Search settings saved"),
            case == "accepted"
        );
        d.notice.clear();
        receipts.poll(&mut d, Some(&reply), time, false);
        assert!(d.notice.is_empty());
    }
}
