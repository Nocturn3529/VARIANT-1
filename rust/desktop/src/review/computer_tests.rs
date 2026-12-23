use super::*;
use crate::{
    deck::Deck,
    review::{
        ComputerReviews,
        tests::{active, seal},
    },
};
use serde_json::json;
use std::time::{Duration, Instant};

fn online() -> (Deck, ComputerReviews) {
    let mut deck = active();
    let chat = deck.chats.get_mut("chat-a").unwrap();
    chat.pending.as_mut().unwrap().ticket = "from-this-window".into();
    chat.generation = Some(3);
    let mut queue = ComputerReviews::default();
    let register = queue.register(&mut deck);
    assert_eq!(register["type"], "desktop:review:register");
    queue.receive(
        &mut deck,
        json!({"type":"desktop:review:registered",
        "request_id":register["request_id"],"ok":true}),
        Instant::now(),
    );
    (deck, queue)
}

fn frame(action: &str, input: Value) -> Value {
    let mut d = json!({"window":null,"view_id":null,"target":null,"input":input,
        "include_text":false,"include_screenshot":false});
    if action != "list_windows" {
        d["window"] =
            json!({"app":"Text Editor","title":"Changes","window_id":"W","pid":41,"hwnd":19});
        d["include_text"] = true.into();
        d["include_screenshot"] = (action != "focus").into();
        if !matches!(action, "observe" | "focus") {
            d["view_id"] = "view123".into();
        }
        if action == "set_value" || (action == "click" && d["input"].get("x").is_none()) {
            d["target"] = json!({"ref":"control:1","name":"Draft","role":"text field"});
        }
    }
    let mut msg = json!({"type":"desktop:review:request","request_id":"request","chat_id":"chat-a",
        "run_id":"run-a","admission_id":"admit-a","remaining_ms":120000,
        "preview":{"schema":"variant1.desktop-review.v1","approval_id":format!("desktop_{}","a".repeat(48)),
        "operation_id":"b".repeat(32),"complete":true,"chat_id":"chat-a","run_id":"run-a",
        "admission_id":"admit-a","kernel_generation":3,"workspace_revision":17,
        "action":action,"details":d}});
    seal(&mut msg);
    msg
}

pub(crate) fn pending(action: &str, input: Value) -> (Deck, ComputerReviews) {
    let (mut deck, mut queue) = online();
    assert!(
        queue
            .receive(&mut deck, frame(action, input), Instant::now())
            .is_none()
    );
    assert!(queue.pending.is_some());
    (deck, queue)
}

#[test]
fn every_supported_action_identifies_the_effect_and_information_returned() {
    for (action, input, label) in [
        (
            "list_windows",
            json!({"query":"Fixture 東京"}),
            "List open windows",
        ),
        ("focus", json!({}), "Bring window to front"),
        ("observe", json!({}), "Inspect window"),
        (
            "click",
            json!({"x":0,"y":42,"button":"right","count":2}),
            "Double-click",
        ),
        ("click", json!({}), "Click"),
        ("click", json!({"action":"invoke"}), "Activate control"),
        (
            "type_text",
            json!({"text":"**plain** «東京»"}),
            "Type into focused control",
        ),
        ("press_key", json!({"keys":"Control+Enter"}), "Press keys"),
        ("press_key", json!({"keys":["Enter","Tab"]}), "Press keys"),
        ("set_value", json!({"value":""}), "Clear control"),
        (
            "set_value",
            json!({"value":"<literal>"}),
            "Replace control value",
        ),
        ("scroll", json!({"x":5,"y":2,"delta":-1}), "Scroll up"),
        ("scroll", json!({"x":2,"y":0,"delta":80}), "Scroll down"),
        (
            "drag",
            json!({"from_x":0,"from_y":0,"to_x":105,"to_y":127}),
            "Drag",
        ),
    ] {
        let (_, queue) = pending(action, input.clone());
        let p = queue.pending.unwrap().preview;
        assert_eq!(p.label, label);
        assert_eq!(p.revision, 17);
        assert_eq!(
            p.share.contains("screenshot"),
            !matches!(action, "focus" | "list_windows")
        );
        for field in ["keys", "value", "text", "query"] {
            if let Some(v) = input.get(field) {
                let literal = v.to_string();
                assert!(p.rows.iter().any(|(_, row)| *row == literal));
            }
        }
        if action != "list_windows" {
            assert!(p.rows.contains(&("Application", r#""Text Editor""#.into())));
            assert!(
                p.rows
                    .contains(&("Process and window", "PID 41 · handle 19".into()))
            );
        }
        if action == "set_value" {
            assert!(p.rows.contains(&("Reference", r#""control:1""#.into())));
        }
    }
}

fn declined(msg: Value) {
    let (mut deck, mut queue) = online();
    let reply = queue.receive(&mut deck, msg, Instant::now()).unwrap();
    assert_eq!(reply["type"], "desktop:review:response");
    assert_eq!(reply["approved"], false);
    assert!(!reply.to_string().contains("details"));
    assert!(queue.pending.is_none());
}

#[test]
fn rejects_hidden_incomplete_sensitive_and_ambiguous_details_even_when_signed() {
    for (path, value) in [
        ("/schema", json!("variant1.patch-review.v1")),
        ("/complete", json!(false)),
        ("/chat_id", json!("chat-b")),
        ("/run_id", json!("run-b")),
        ("/admission_id", json!("elsewhere")),
        ("/kernel_generation", json!(0)),
        ("/workspace_revision", Value::Null),
        ("/operation_id", json!("b".repeat(31))),
        ("/approval_id", json!("patch_test")),
        ("/details/window/pid", json!(0)),
        ("/details/window/hwnd", json!(-1)),
        ("/details/window/title", json!("hidden\u{202e}field")),
        ("/details/window/app", json!("a\u{e0067}b")),
        ("/details/target/name", json!("Password")),
        ("/details/target/role", json!("SecureTextField")),
        ("/details/view_id", json!("")),
        ("/details/target", Value::Null),
        ("/details/input/value", json!("a\u{200b}b")),
        ("/details/input/value", json!("basic abc")),
        ("/details/input/value", json!("API-Key: example")),
        ("/details/input/value", json!("[truncated]")),
        ("/details/input/value", json!("data:image/png;base64,abc")),
        ("/details/input/value", json!("x".repeat(4097))),
        ("/details/include_text", json!(1)),
    ] {
        let mut msg = frame("set_value", json!({"value":"abc"}));
        *msg["preview"].pointer_mut(path).unwrap() = value;
        seal(&mut msg);
        declined(msg);
    }
    for (action, input) in [
        ("type_text", json!({"text":"abc","submit":true})),
        ("click", json!({"x":4,"y":5})),
        ("click", json!({"action":"invoke","count":2})),
        ("click", json!({"button":"wrong"})),
        ("press_key", json!({"keys":[""]})),
        ("press_key", json!({"keys":"an arbitrary sentence"})),
        ("observe", json!({"data_b64":"png"})),
        ("list_windows", json!({"app":"wrong"})),
        ("scroll", json!({"x":-1,"y":0,"delta":5})),
        ("scroll", json!({"x":0,"y":0,"delta":0})),
        ("drag", json!({"from_x":0,"from_y":0,"to_x":33})),
        ("unknown", json!({})),
    ] {
        declined(frame(action, input));
    }
    let mut msg = frame("list_windows", json!({}));
    msg["preview"]["details"]["input"] = json!({"query":"changed"});
    declined(msg.clone());
    msg["preview"]["binding"] = json!({"private":"opaque"});
    seal(&mut msg);
    declined(msg);
}

#[test]
fn consent_is_once_per_operation_and_never_carries_the_preview() {
    let now = Instant::now();
    let input = json!({"text":"private synthetic input"});
    let mut msg = frame("type_text", input.clone());
    let (mut deck, mut queue) = pending("type_text", input);
    assert!(queue.receive(&mut deck, msg.clone(), now).is_none());
    queue.pending.as_mut().unwrap().mark_viewed();
    let reply = queue.decide(&deck, true, now).unwrap();
    assert_eq!(
        reply,
        json!({"type":"desktop:review:response","request_id":"request","chat_id":"chat-a",
        "run_id":"run-a","admission_id":"admit-a","approval_id":msg["preview"]["approval_id"],
        "preview_digest":msg["preview"]["preview_digest"],"approved":true})
    );
    assert!(queue.decide(&deck, true, now).is_none());
    for event in ["patch:review:ack", "desktop:review:ack"] {
        queue.receive(
            &mut deck,
            json!({"type":event,"request_id":"request","approved":true,"accepted":true}),
            now,
        );
        assert_eq!(queue.waiting(), event.starts_with("patch"));
    }
    msg["request_id"] = "replacement".into();
    msg["preview"]["approval_id"] = format!("desktop_{}", "c".repeat(48)).into();
    seal(&mut msg);
    assert_eq!(
        queue.receive(&mut deck, msg, now).unwrap()["approved"],
        false
    );
    assert!(!queue.waiting());
}

#[test]
fn rechecks_owner_generation_and_deadline_on_the_button_frame() {
    for reason in [
        "unseen",
        "ticket",
        "another ticket",
        "chat",
        "run",
        "admission",
        "stop",
        "project",
        "generation",
        "expired",
    ] {
        let (mut deck, mut queue) = pending("list_windows", json!({}));
        let mut now = Instant::now();
        let p = queue.pending.as_mut().unwrap();
        p.mark_viewed();
        let chat = deck.chats.get_mut("chat-a").unwrap();
        let turn = chat.pending.as_mut().unwrap();
        match reason {
            "unseen" => p.viewed[0] = false,
            "ticket" => turn.ticket.clear(),
            "another ticket" => turn.ticket.push_str("-new"),
            "chat" => deck.active = "other".into(),
            "run" => turn.run.push('1'),
            "admission" => turn.admission.push('2'),
            "stop" => turn.stopping = true,
            "project" => deck.sessions[0].root.push('x'),
            "generation" => chat.generation = Some(4),
            "expired" => now = p.expires,
            _ => unreachable!(),
        }
        assert_eq!(
            queue.decide(&deck, true, now).unwrap()["approved"],
            false,
            "{reason}"
        );
        assert!(!queue.waiting());
    }
}

#[test]
fn closure_or_lost_receipt_never_sends_another_decision() {
    let now = Instant::now();
    let (mut deck, mut queue) = pending("list_windows", json!({}));
    for chat in ["other", "chat-a"] {
        queue.receive(
            &mut deck,
            json!({"type":"desktop:review:closed","request_id":"request","chat_id":chat}),
            now,
        );
        assert_eq!(queue.waiting(), chat == "other");
    }
    assert!(queue.decide(&deck, true, now).is_none());
    let (mut deck, mut queue) = pending("list_windows", json!({}));
    queue.pending.as_mut().unwrap().mark_viewed();
    assert_eq!(queue.decide(&deck, true, now).unwrap()["approved"], true);
    queue.disconnect(&mut deck);
    assert!(deck.current().unwrap().notice.contains("wasn’t confirmed"));
    assert!(
        queue
            .tick(&mut deck, now + Duration::from_secs(180))
            .is_none()
    );
    assert!(queue.decide(&deck, true, now).is_none());
}

#[test]
fn unsupported_registration_is_scoped_to_the_matching_request() {
    let mut deck = active();
    let mut queue = ComputerReviews::default();
    let register = queue.register(&mut deck);
    let mut err = json!({"type":"error","request_id":"other","error":"unsupported_operation"});
    assert!(!queue.failed(&mut deck, &err));
    err["request_id"] = register["request_id"].clone();
    assert!(queue.failed(&mut deck, &err));
    assert!(!queue.failed(&mut deck, &err));
    assert_eq!(queue.epoch, 0);
    assert!(
        queue
            .receive(&mut deck, frame("list_windows", json!({})), Instant::now())
            .is_none()
    );
    assert!(!queue.waiting());
}
