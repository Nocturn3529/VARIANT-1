use super::*;
use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Shape};

fn id(command: &Value) -> &str {
    let raw = command["request_id"].as_str().unwrap();
    let parsed = Uuid::parse_str(raw).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), raw);
    raw
}

fn registered(command: &Value) -> Value {
    json!({"type":"browser:host:registered","request_id":id(command),"schema":SCHEMA,
           "embedded":false,"available":true,"active_runs":[]})
}

pub(crate) fn register(deck: &mut Deck) {
    let now = Instant::now();
    let r = &mut deck.managed_browser;
    let command = r.register(true, now).unwrap();
    assert_eq!(
        command,
        json!({"type":"browser:host:register-managed","request_id":id(&command),"schema":"variant1.managed-only.v1"})
    );
    assert!(r.permits(&command, now));
    assert!(r.register(true, now).is_none());
    assert!(r.receive(&registered(&command), now));
    assert!(r.ready());
    assert!(!r.permits(&command, now));
}

fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.online(3);
    deck.active = "chat-a".into();
    deck.chats.entry(deck.active.clone()).or_default().loaded = true;
    register(&mut deck);
    deck
}

fn settings(command: &Value) -> Value {
    json!({"type":"browser:settings","request_id":id(command),
        "catalog":{"modes":["managed"],"managed_only":true,"fields":[],"external_confirmation_required":true},
        "default":{"selection":{"mode":"embedded"},"revision":77},"browsers":[]})
}

fn state(command: &Value) -> Value {
    json!({"type":"browser:state","request_id":id(command),"chat_id":"chat-a",
           "selection":{"mode":"embedded"},"selection_source":"default",
           "revision":2,"state":"selection_required"})
}

fn panel(deck: &Deck, now: Instant) -> Box<Panel> {
    let (mut panel, cmd) = Panel::open(deck, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"browser:settings:get","request_id":id(&cmd)})
    );
    assert!(panel.permits(deck, &cmd, now));
    let state_cmd = panel.receive(deck, &settings(&cmd), now).unwrap();
    assert_eq!(
        state_cmd,
        json!({"type":"browser:state:get","chat_id":"chat-a","request_id":id(&state_cmd)})
    );
    assert_ne!(id(&cmd), id(&state_cmd));
    assert!(!panel.permits(deck, &cmd, now));
    assert!(panel.receive(deck, &state(&state_cmd), now).is_none());
    assert_eq!(panel.current, Some(Status::Required(2)));
    panel
}

#[test]
fn only_fresh_exact_managed_registration_enables_the_panel() {
    let now = Instant::now();
    for (key, value) in [
        ("type", json!("error")),
        ("schema", json!("variant1.managed-only.v2")),
        (
            "active_runs",
            json!([{"owner_chat_id":"chat-a","run_id":"1"}]),
        ),
        ("available", json!(false)),
        ("embedded", json!(true)),
        ("embedded", json!(0)),
        ("page_actions", json!(true)),
    ] {
        let mut d = Deck::default();
        let cmd = d.managed_browser.register(false, now).unwrap();
        let mut reply = registered(&cmd);
        reply[key] = value;
        assert!(d.managed_browser.receive(&reply, now));
        assert!(!d.managed_browser.receive(&registered(&cmd), now));
        assert!(!d.managed_browser.ready());
    }
    let mut d = deck();
    d.offline();
    d.online(4);
    assert!(Panel::open(&d, now).is_none());
    let cmd = d.managed_browser.register(false, now).unwrap();
    assert!(
        !d.managed_browser
            .receive(&json!({"type":"error","request_id":"wrong"}), now)
    );
    assert!(d.managed_browser.receive(&registered(&cmd), now + TIMEOUT));
    assert!(!d.managed_browser.ready());
}

#[test]
fn settings_and_state_reads_never_upgrade_a_missing_or_unsupported_choice() {
    let now = Instant::now();
    let d = deck();
    for (key, value) in [
        ("modes", json!(["embedded", "managed"])),
        ("modes", json!(["managed", "managed"])),
        ("managed_only", json!(1)),
        ("fields", json!([{}])),
        ("external_confirmation_required", json!(false)),
    ] {
        let (mut p, cmd) = Panel::open(&d, now).unwrap();
        let mut reply = settings(&cmd);
        reply["catalog"][key] = value;
        assert!(p.receive(&d, &reply, now).is_none());
        assert!(p.waiting.is_none() && p.current.is_none());
    }
    let (mut p, cmd) = Panel::open(&d, now).unwrap();
    let mut reply = settings(&cmd);
    reply["catalog"]["modes"] = json!([]);
    let query = p.receive(&d, &reply, now).unwrap();
    let mut info = state(&query);
    assert!(p.receive(&d, &info, now).is_none());
    assert_eq!(p.current, Some(Status::Unavailable));
    for mode in ["embedded", "personal", "cloud", "cdp", "managed"] {
        info["selection"]["mode"] = json!(mode);
        assert_eq!(status(&info, true), Some(Status::Required(2)));
    }
    info["state"] = json!("ready");
    assert_eq!(status(&info, true), None);
    info["selection_source"] = json!("chat");
    info["approved_for_process"] = json!(true);
    info["selection"] = selection();
    assert_eq!(status(&info, true), Some(Status::Approved(2, "Connected")));
    assert!(matches!(status(&info, false), Some(Status::Approved(2, _))));
    info["selection"]["record_sessions"] = json!(true);
    assert_eq!(status(&info, true), None);
    assert_eq!(status(&info, false), None);
}

#[test]
fn only_the_latest_state_reply_for_the_viewed_chat_can_offer_approval() {
    let now = Instant::now();
    let mut d = deck();
    let (mut p, first) = Panel::open(&d, now).unwrap();
    let old = p.receive(&d, &settings(&first), now).unwrap();
    let mut reply = state(&old);
    reply["chat_id"] = json!("chat-b");
    assert!(p.receive(&d, &reply, now).is_none());
    assert!(p.current.is_none());

    let next = p.request(&d, Step::Settings, now).unwrap();
    let query = p.receive(&d, &settings(&next), now).unwrap();
    assert_ne!(id(&old), id(&query));
    assert!(p.receive(&d, &state(&old), now).is_none());
    assert!(p.expects(&query) && p.current.is_none());
    d.chats.get_mut("chat-a").unwrap().history_unavailable = true;
    assert!(!p.permits(&d, &query, now));
    assert!(p.receive(&d, &state(&query), now).is_none());
    assert!(p.current.is_none() && p.waiting.is_none());
}

#[test]
fn disconnect_change_of_chat_pending_turn_and_expiry_fence_approval() {
    let now = Instant::now();
    let mut d = deck();
    let mut p = panel(&d, now);
    assert!(p.request(&d, Step::Save { revision: 2 }, now).is_none());
    p.reviewing = true;
    assert!(p.request(&d, Step::Save { revision: 77 }, now).is_none());
    d.chats.get_mut("chat-a").unwrap().pending = Some(Default::default());
    assert!(p.request(&d, Step::Save { revision: 2 }, now).is_none());
    d.chats.get_mut("chat-a").unwrap().pending = None;
    d.switching = Some(("chat-b".into(), now));
    assert!(!p.valid(&d));
    d.switching = None;
    d.active = "chat-b".into();
    d.chats.entry(d.active.clone()).or_default().loaded = true;
    assert!(!p.valid(&d));
    d.active = "chat-a".into();
    let (mut fresh, cmd) = Panel::open(&d, now).unwrap();
    assert!(fresh.receive(&d, &settings(&cmd), now + TIMEOUT).is_none());
    assert!(!fresh.expects(&cmd));
    d.offline();
    assert!(!p.valid(&d));
    d.online(4);
    register(&mut d);
    assert!(!p.valid(&d));
}

#[test]
fn one_scoped_confirmation_requires_an_exact_new_receipt() {
    let now = Instant::now();
    let d = deck();
    for (key, value) in [
        ("chat_id", json!("chat-b")),
        ("scope", json!("default")),
        ("revision", json!(2)),
        ("ok", json!(false)),
        ("approved_for_process", json!(false)),
        (
            "selection",
            json!({"mode":"managed","headed":true,"record_sessions":false}),
        ),
        ("trace", json!({})),
        ("error", json!({"code":"revision_conflict"})),
        ("ok", json!(true)),
    ] {
        let mut p = panel(&d, now);
        p.reviewing = true;
        let cmd = p.request(&d, Step::Save { revision: 2 }, now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"browser:selection:set","scope":"chat","chat_id":"chat-a",
            "request_id":id(&cmd),"expected_revision":2,"confirmed":true,
            "selection":{"mode":"managed","headed":false,"record_sessions":false}})
        );
        assert!(p.permits(&d, &cmd, now));
        let mut other = cmd.clone();
        other["allow_next_trace"] = json!(true);
        assert!(!p.permits(&d, &other, now));
        assert!(p.request(&d, Step::Save { revision: 2 }, now).is_none());
        let mut result = json!({"type":"browser:selection:result","chat_id":"chat-a","request_id":id(&cmd),
            "ok":true,"revision":3,"scope":"chat","approved_for_process":true,"selection":selection()});
        let valid = result[key] == value;
        result[key] = value;
        assert!(p.receive(&d, &result, now).is_none());
        assert_eq!(matches!(p.current, Some(Status::Approved(..))), valid);
        assert!(!p.permits(&d, &cmd, now));
        assert!(p.waiting.is_none());
    }
}

fn draw(ctx: &Context, p: &mut Panel, deck: &Deck, at: Option<Pos2>, label: &str) -> Option<Pos2> {
    let mut input = RawInput::default();
    if let Some(pos) = at {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut output = ctx.run_ui(input, |ui| {
        assert!(p.draw(ui, deck, Instant::now(), |_, _| {}).is_none());
    });
    output.textures_delta.clear();
    output.shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(text) if text.galley.text() == label => {
            Some(text.visual_bounding_rect().center())
        }
        _ => None,
    })
}

#[test]
fn tab_review_needs_an_active_grant_for_the_visible_idle_chat() {
    let now = Instant::now();
    let mut d = deck();
    let mut p = panel(&d, now);
    assert_eq!(p.preview_revision(&d), None);
    for revision in [0, -1, 1 << 53] {
        p.current = Some(Status::Approved(revision, "Connected"));
        assert_eq!(p.preview_revision(&d), None);
    }
    p.current = Some(Status::Approved(7, "Connected"));
    assert_eq!(p.preview_revision(&d), Some(7));
    p.reviewing = true;
    assert_eq!(p.preview_revision(&d), None);
    p.reviewing = false;
    d.chats.get_mut("chat-a").unwrap().pending = Some(Default::default());
    assert_eq!(p.preview_revision(&d), None);
    d.chats.get_mut("chat-a").unwrap().pending = None;
    d.active = "chat-b".into();
    assert_eq!(p.preview_revision(&d), None);
    d.active = "chat-a".into();
    assert!(p.request(&d, Step::Settings, now).is_some());
    assert_eq!(p.preview_revision(&d), None);
    d.offline();
    assert_eq!(p.preview_revision(&d), None);
}

#[test]
fn revoke_requires_an_idle_chat_and_the_exact_current_grant() {
    let now = Instant::now();
    let mut d = deck();
    let mut p = panel(&d, now);
    let revoke = || Step::Revoke { revision: 2 };
    p.reviewing = true;
    assert!(p.request(&d, revoke(), now).is_none());
    p.current = Some(Status::Approved(2, "Connected"));
    p.reviewing = false;
    assert!(p.request(&d, revoke(), now).is_none());
    p.reviewing = true;
    d.managed_browser.revoke = false;
    assert!(p.request(&d, revoke(), now).is_none());
    d.managed_browser.revoke = true;
    assert!(p.request(&d, Step::Revoke { revision: 1 }, now).is_none());
    assert!(p.request(&d, Step::Save { revision: 2 }, now).is_none());
    d.chats.get_mut("chat-a").unwrap().pending = Some(Default::default());
    assert!(p.request(&d, revoke(), now).is_none());
    d.chats.get_mut("chat-a").unwrap().pending = None;
    let cmd = p.request(&d, revoke(), now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"browser:selection:revoke","scope":"chat","chat_id":"chat-a",
        "request_id":id(&cmd),"confirmed":true,"selection":selection(),"expected_revision":2})
    );
    assert!(p.permits(&d, &cmd, now));
    assert!(p.request(&d, revoke(), now).is_none());
    d.offline();
    assert!(!p.permits(&d, &cmd, now));
}

#[test]
fn only_a_confirmed_revoke_preserves_the_saved_revision() {
    let now = Instant::now();
    let d = deck();
    for (key, value) in [
        ("type", json!("browser:selection:result")),
        ("scope", json!("default")),
        ("approved_for_process", json!(true)),
        ("revision", json!(3)),
        ("chat_id", json!("chat-b")),
        ("selection", json!({"mode":"managed"})),
        ("error", json!({"code":"session_busy"})),
        ("ok", json!(false)),
        ("ok", json!(true)),
    ] {
        let mut p = panel(&d, now);
        p.current = Some(Status::Approved(2, "Connected"));
        p.reviewing = true;
        let cmd = p.request(&d, Step::Revoke { revision: 2 }, now).unwrap();
        let mut result = json!({"type":"browser:selection:revoked","chat_id":"chat-a","request_id":id(&cmd),
            "ok":true,"scope":"chat","revision":2,"approved_for_process":false,"selection":selection()});
        let valid = result[key] == value;
        result[key] = value;
        assert!(p.receive(&d, &result, now).is_none());
        assert_eq!(p.current, valid.then_some(Status::Revoked));
        assert!(!p.reviewing && p.waiting.is_none());
    }
}

#[test]
fn review_and_back_do_not_submit_a_choice() {
    let d = deck();
    let mut p = panel(&d, Instant::now());
    let ctx = Context::default();
    draw(&ctx, &mut p, &d, None, "");
    let review = draw(&ctx, &mut p, &d, None, "Use managed browser…").unwrap();
    draw(&ctx, &mut p, &d, Some(review), "");
    assert!(p.reviewing);
    let back = draw(&ctx, &mut p, &d, None, "Back").unwrap();
    draw(&ctx, &mut p, &d, Some(back), "");
    assert!(!p.reviewing);
    assert!(p.waiting.is_none());
    p.current = Some(Status::Approved(2, "Connected"));
    draw(&ctx, &mut p, &d, None, "");
    let revoke = draw(&ctx, &mut p, &d, None, "Revoke access…").unwrap();
    draw(&ctx, &mut p, &d, Some(revoke), "");
    assert!(p.reviewing);
    let back = draw(&ctx, &mut p, &d, None, "Back").unwrap();
    draw(&ctx, &mut p, &d, Some(back), "");
    assert!(!p.reviewing && p.waiting.is_none());
    assert_eq!(p.current, Some(Status::Approved(2, "Connected")));
}
