use super::*;
use crate::deck::Deck;

fn policy() -> Value {
    json!({"revision":"c".repeat(64),"profiles":["internal_json","internal_prose","vision"],
        "capabilities":{"automatic_retry":false,"automatic_reroute":false,"manual_offers":true,"auxiliary_dispatch":false,"confirmation_required":true},
        "config":{"enabled":true,"max_attempts":3,"max_wait_seconds":1.5,
            "fallback_routes":[{"mode":"cloud","provider":"backup","model":"team/name","reasoning_effort":"high"},
                {"mode":"local","provider":"local","model":"small.gguf"}],
            "auxiliary_routes":{"vision":[{"mode":"cloud","provider":"other","model":"eyes","reasoning_enabled":false}]}}})
}

#[test]
fn provider_recovery_rejects_unexpected_capabilities_and_sensitive_route_text() {
    let raw = policy();
    let saved = Policy::parse(&raw).unwrap();
    assert_eq!(
        saved.backups,
        [
            "backup  /  team/name  ·  Reasoning high",
            "local  /  small.gguf"
        ]
    );
    assert_eq!(saved.auxiliary[0].1, ["other  /  eyes  ·  Reasoning off"]);
    for (ptr, invalid) in [
        ("/capabilities/automatic_retry", json!(true)),
        ("/capabilities/manual_offers", json!(false)),
        ("/capabilities/auxiliary_dispatch", json!(true)),
        ("/capabilities/confirmation_required", json!(false)),
        ("/revision", json!("missing")),
        ("/config/max_wait_seconds", json!(601)),
        ("/config/fallback_routes/1/provider", json!("different")),
        ("/config/max_attempts", json!(0)),
        ("/config/fallback_routes/0/model", json!("sk-fixture")),
        (
            "/config/fallback_routes/0/reasoning_effort",
            json!("x\u{202e}y"),
        ),
        (
            "/config/fallback_routes/0/provider",
            json!("https://example.test"),
        ),
        ("/config/auxiliary_routes", json!({"other":[]})),
    ] {
        let mut bad = raw.clone();
        *bad.pointer_mut(ptr).unwrap() = invalid;
        assert!(Policy::parse(&bad).is_none(), "{ptr}");
    }
}

fn sample() -> (Deck, Value, Value, Value) {
    let mut deck = Deck::default();
    deck.online(8);
    deck.recovery.native = true;
    deck.active = "here".into();
    let chat = deck.chats.entry("here".into()).or_default();
    chat.loaded = true;
    chat.draft = "synthetic".into();
    let ticket = deck.submit().unwrap()["ticket_id"].clone();
    let run = "b".repeat(48);
    let manifest = format!("mreq_{}", "3".repeat(32));
    let mut done = json!({"type":"start","source":"chat","session_id":"here","run_id":run,"ticket_id":ticket,"admission_id":"a".repeat(48)});
    deck.ingest(done.clone());
    done["type"] = json!("done");
    done["status"] = json!("error");
    done["durable"] = json!(true);
    done["cancelled"] = json!(false);
    let request = json!({"type":"model:request_manifest","session_id":"here","run_id":run,"manifest_id":manifest});
    let offer = json!({"type":"provider-recovery:offer","session_id":"here","run_id":run,"manifest_id":manifest,"revision":"a".repeat(64),
        "automatic":false,"confirmation_required":true,"reason":"rate_limit","status_code":429,"remaining_attempts":2,"cooldown_seconds":13,
        "eligible":[{"mode":"cloud","provider":"backup","model":"team/name"}],
        "unavailable":[{"index":0,"reason":"manual_local_selection_required"}]});
    (deck, request, offer, done)
}

#[test]
fn matching_offers_wait_for_error_and_never_dispatch() {
    let (mut d, request, offer, done) = sample();
    assert!(d.ingest(request).is_empty());
    assert!(d.ingest(offer.clone()).is_empty());
    assert!(d.suggestions.visible.is_none());
    let out = d.ingest(done);
    assert!(!out.iter().any(|msg| matches!(
        msg["type"].as_str(),
        Some("chat" | "mode:set" | "provider-recovery:set")
    )));
    let shown = d.suggestions.visible.as_ref().unwrap();
    assert_eq!(shown.alternatives, ["backup  /  team/name"]);
    assert_eq!((shown.cooldown, shown.unavailable), (13, 1));
    assert!(d.current().unwrap().draft.is_empty());
    d.ingest(offer);
    assert!(d.suggestions.visible.is_some());
    d.chats.get_mut("here").unwrap().draft = "next".into();
    d.submit().unwrap();
    assert!(d.suggestions.visible.is_none());
}

#[test]
fn offer_identity_and_manual_status_are_required() {
    for (field, invalid) in [
        ("automatic", json!(true)),
        ("confirmation_required", json!(false)),
        ("revision", json!("x")),
        ("session_id", json!("there")),
        ("manifest_id", json!("wrong")),
        ("run_id", json!("1".repeat(48))),
        ("status_code", json!(401)),
        ("remaining_attempts", json!(0)),
        ("cooldown_seconds", json!(14401)),
        ("unavailable", json!([{"index":3,"reason":"context"}])),
        (
            "eligible",
            json!([{"mode":"local","provider":"local","model":"model.gguf"}]),
        ),
    ] {
        let (mut d, request, mut offer, done) = sample();
        d.ingest(request);
        offer[field] = invalid;
        d.ingest(offer);
        d.ingest(done);
        assert!(d.suggestions.visible.is_none(), "{field}");
    }
    for (field, invalid) in [
        ("status", json!("ok")),
        ("cancelled", json!(true)),
        ("durable", json!(false)),
        ("source", json!("goal")),
        ("admission_id", json!("wrong")),
        ("ticket_id", json!("wrong")),
        ("run_id", json!("wrong")),
    ] {
        let (mut d, request, offer, mut done) = sample();
        d.ingest(request);
        d.ingest(offer);
        done[field] = invalid;
        d.ingest(done);
        assert!(d.suggestions.visible.is_none(), "{field}");
    }
}

#[test]
fn no_offers_across_request_order_navigation_or_connection_boundaries() {
    for n in 0..5 {
        let (mut d, request, offer, done) = sample();
        if n != 0 {
            d.ingest(request);
        }
        d.ingest(offer.clone());
        match n {
            1 => {
                d.navigate(Some("there")).unwrap();
            }
            2 => d.offline(),
            3 => {
                d.ingest(offer);
            }
            4 => {
                d.ingest(json!({"type":"chat:session:error","session_id":"here","error":"session_unavailable"}));
            }
            _ => {}
        }
        d.ingest(done);
        assert!(d.suggestions.visible.is_none());
    }
}
