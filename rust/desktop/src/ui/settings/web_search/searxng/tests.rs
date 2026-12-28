use super::*;
use crate::ui::settings::tests::render;

const ADDRESS: &str = "http://[::1]:8888";

fn state(req: &Value, operation: &str) -> Value {
    json!({"type":"searxng:status","operation":operation,"request_id":req["request_id"],"ok":true,
        "ready":false,"managed":true,"autostart":false,"running":false,"owned":false,"docker_available":true,
        "base_url":ADDRESS,"container_name":"local-search","docker_image":"example.invalid/local:1",
        "runtime":"docker","allowed_actions":["check","start"]})
}

fn cached(now: Instant, action: Action) -> Service {
    let mut s = Service::default();
    let req = s.snapshot(now).unwrap();
    assert_eq!(
        req,
        json!({"type":"searxng:status","passive":true,"request_id":req["request_id"]})
    );
    assert!(s.snapshot(now).is_none());
    let mut msg = state(&req, "snapshot");
    if action == Action::Stop {
        msg["allowed_actions"] = json!(["stop"]);
        msg["running"] = json!(true);
        msg["owned"] = json!(true);
    }
    assert!(s.receive(&msg, now));
    assert!(s.status.as_ref().unwrap().permits(action));
    s
}

fn proof(req: &Value) -> Value {
    let mut msg = state(req, "review");
    msg["action"] = req["review"].clone();
    msg["review_id"] = json!("b".repeat(64));
    msg["expires_in_ms"] = json!(120000);
    msg["runtime"] = json!("podman");
    if msg["action"] == "stop" {
        msg["allowed_actions"] = json!(["stop"]);
        msg["running"] = json!(true);
        msg["owned"] = json!(true);
    }
    msg
}

fn reviewed(now: Instant, action: Action) -> Service {
    let mut s = cached(now, action);
    assert!(s.decide(true, now).is_none());
    let req = s.inspect(action, now).unwrap();
    assert_eq!(
        req,
        json!({"type":"searxng:status","review":action.id(),"request_id":req["request_id"],"expected_base_url":ADDRESS})
    );
    assert!(s.receive(&proof(&req), now));
    assert!(s.review.is_some() && s.pending.is_none());
    assert_eq!(s.status.as_ref().unwrap().runtime, "podman");
    s
}

#[test]
fn actions_are_single_use_and_decline_is_bound_to_same_review() {
    let now = Instant::now();
    for action in [Action::Check, Action::Start, Action::Stop] {
        for approved in [false, true] {
            let mut s = reviewed(now, action);
            let req = s.decide(approved, now).unwrap();
            assert_eq!(
                req,
                json!({"type":action.command(),"request_id":req["request_id"],
            "approved":approved,"expected_base_url":ADDRESS,"review_id":"b".repeat(64)})
            );
            assert!(s.decide(true, now).is_none() && s.snapshot(now).is_none());
            let mut msg = state(&req, "decision");
            msg["action"] = json!(action.id());
            msg["review_id"] = req["review_id"].clone();
            msg["approved"] = json!(approved);
            assert!(s.receive(&msg, now));
            assert!(!s.receive(&msg, now));
            assert!(s.notice.is_some() && !s.status.as_ref().unwrap().ready);
            assert!(s.inspect(Action::Check, now).is_none());
            assert!(s.snapshot(now).is_some());
        }
    }
}

#[test]
fn active_controls_need_an_exact_local_service_and_allowed_state() {
    let mut msg = state(&json!({}), "snapshot");
    for base in [
        "http://127.0.0.1",
        "http://127.0.0.1:65535",
        "http://[::1]",
        ADDRESS,
    ] {
        msg["base_url"] = json!(base);
        assert!(Status::parse(&msg).unwrap().permits(Action::Check));
    }
    for base in [
        "http://localhost",
        "http://127.0.0.2",
        "http://127.0.0.1:0",
        "http://[::1]:80",
        "https://127.0.0.1",
        "http://127.0.0.1/",
        "http://user@127.0.0.1",
        "http://127.0.0.1/a",
        "http://127.0.0.1#x",
        "https://example.invalid",
    ] {
        msg["base_url"] = json!(base);
        assert!(Status::parse(&msg).is_none(), "{base}");
    }
    msg["allowed_actions"] = json!([]);
    assert!(!Status::parse(&msg).unwrap().permits(Action::Check));
    let mut stop = state(&json!({}), "snapshot");
    stop["allowed_actions"] = json!(["stop"]);
    stop["running"] = json!(true);
    stop["owned"] = json!(true);
    assert!(Status::parse(&stop).unwrap().permits(Action::Stop));
    stop["managed"] = json!(false);
    assert!(Status::parse(&stop).is_none());
    for (field, value) in [
        ("managed", json!(false)),
        ("ready", json!(true)),
        ("owned", json!(true)),
        ("running", json!(true)),
        ("runtime", json!("arbitrary")),
        ("docker_available", json!(false)),
        ("docker_image", json!("bad image")),
        ("container_name", json!("-cmd")),
        ("allowed_actions", json!(["stop"])),
        ("allowed_actions", json!(["check", "check"])),
        ("allowed_actions", json!(["install"])),
    ] {
        let mut bad = state(&json!({}), "snapshot");
        bad[field] = value;
        assert!(Status::parse(&bad).is_none(), "{field}");
    }
}

#[test]
fn wrong_action_changed_address_and_malformed_proofs_retire_the_review() {
    let now = Instant::now();
    for (field, value) in [
        ("action", json!("start")),
        ("operation", json!("snapshot")),
        ("type", json!("other")),
        ("base_url", json!("http://127.0.0.1:8888")),
        ("container_name", json!("another")),
        ("docker_image", json!("other:tag")),
        ("review_id", json!("B".repeat(64))),
        ("expires_in_ms", json!(120001)),
        ("expires_in_ms", json!(0)),
        ("approved", json!(true)),
        ("ok", json!(false)),
    ] {
        let mut s = cached(now, Action::Check);
        let req = s.inspect(Action::Check, now).unwrap();
        let mut reply = proof(&req);
        reply[field] = value;
        assert!(s.receive(&reply, now));
        assert!(
            s.review.is_none() && s.status.is_none() && s.decide(true, now).is_none(),
            "{field}"
        );
        assert!(!s.receive(&proof(&req), now));
    }
}

#[test]
fn unrelated_replies_do_not_confirm_or_reset_the_deadline() {
    let now = Instant::now();
    let mut s = reviewed(now, Action::Start);
    assert!(s.decide(true, now + Duration::from_secs(120)).is_none());
    assert_eq!(s.notice, Some(EXPIRED));
    for (field, value) in [
        ("operation", json!("review")),
        ("action", json!("stop")),
        ("approved", json!(false)),
        ("review_id", json!("a".repeat(64))),
        ("base_url", json!("http://127.0.0.1")),
        ("ok", json!(false)),
    ] {
        let mut s = reviewed(now, Action::Start);
        let req = s.decide(true, now).unwrap();
        let mut reply = state(&req, "decision");
        reply["action"] = json!("start");
        reply["approved"] = json!(true);
        reply["review_id"] = req["review_id"].clone();
        reply[field] = value;
        assert!(!s.receive(&json!({"request_id":"other"}), now));
        assert!(s.receive(&reply, now));
        assert!(s.notice == Some(UNKNOWN) && s.status.is_none(), "{field}");
    }
    let mut s = reviewed(now, Action::Check);
    let req = s.decide(true, now).unwrap();
    s.tick(now + Duration::from_secs(239));
    assert!(s.pending.is_some());
    s.tick(now + Duration::from_secs(240));
    assert!(s.notice == Some(UNKNOWN) && s.pending.is_none());
    assert!(!s.failed(&req) && s.decide(true, now).is_none());
}

#[test]
fn opening_provider_choices_never_queries_a_service_and_navigation_drops_the_review() {
    let now = Instant::now();
    let mut deck = Deck::default();
    deck.online(3);
    deck.active = "local".into();
    deck.web_search_choices = true;
    let (mut ordinary, req) = Panel::open(&deck, now).unwrap();
    assert_eq!(req["type"], "web_search:choices:get");
    assert!(ordinary.failed(&req) && ordinary.open_service(now).is_none());
    deck.searxng_review = true;
    let (mut panel, read) = Panel::open(&deck, now).unwrap();
    assert_eq!(read["type"], "web_search:choices:get");
    assert!(panel.service.is_none() && panel.open_service(now).is_none());
    assert!(panel.failed(&read));
    let req = panel.open_service(now).unwrap();
    assert_eq!(req["passive"], true);
    assert!(panel.refresh(now).is_none());
    panel.service = Some(Box::new(reviewed(now, Action::Start)));
    let ctx = Context::default();
    let draw = |hit: Option<Pos2>, p: &mut Panel| {
        render(&ctx, hit, 360., |ui| {
            p.draw(ui, &mut sidebar::Manager::default(), now)
        })
    };
    let (labels, cmd) = draw(None, &mut panel);
    assert!(cmd.is_none());
    for label in [
        "Podman",
        "Start service",
        "Cancel",
        ADDRESS,
        "local-search",
        "example.invalid/local:1",
    ] {
        assert!(labels.contains_key(label), "{label}");
    }
    let (_, cancel) = draw(Some(labels["Cancel"]), &mut panel);
    assert_eq!(cancel.unwrap()["approved"], false);
    assert!(panel.current(&deck));
    deck.active = "elsewhere".into();
    assert!(!panel.current(&deck));
    deck.offline();
    assert!(!deck.searxng_review);
    let mut settings = Settings {
        search: Some(Box::new(panel)),
        ..Default::default()
    };
    settings.search_changed();
    assert!(settings.search.unwrap().service.is_none());
}

#[test]
fn an_in_flight_service_decision_remains_visible_until_its_own_deadline() {
    let now = Instant::now();
    let mut service = reviewed(now, Action::Start);
    assert!(!service.saving());
    service.decide(true, now).unwrap();
    assert!(service.saving());
    assert_eq!(service.background(now + Duration::from_secs(239)), None);
    assert_eq!(
        service.background(now + Duration::from_secs(240)),
        Some(UNKNOWN)
    );
    assert!(!service.saving());
}
