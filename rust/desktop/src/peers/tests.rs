use super::*;

#[path = "controller_tests.rs"]
pub(crate) mod controller_tests;
#[path = "launch_tests.rs"]
pub(crate) mod launch_tests;
#[path = "permission_tests.rs"]
pub(crate) mod permission_tests;
#[path = "sessions_tests.rs"]
pub(crate) mod sessions_tests;
#[path = "setup_tests.rs"]
pub(crate) mod setup_tests;

fn session() -> Deck {
    let mut deck = Deck::default();
    deck.online(5);
    deck.active = "a".into();
    deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
    deck
}

fn reply(command: &Value, result: Value) -> Value {
    let operation = command["type"]
        .as_str()
        .unwrap()
        .strip_prefix("peers:")
        .unwrap();
    json!({"type":"peers:result","operation":operation,"request_id":command["request_id"],"chat_id":"a","ok":true,"result":result})
}

fn inbox() -> Value {
    json!({"peer_id":"chat:a","direction":"incoming","cursor":0,"messages":[],"has_more":false,"next_before":null})
}

fn first_page(now: Instant) -> (Deck, Box<Panel>) {
    let deck = session();
    let (mut p, read) = Panel::open(&deck, now, Runtime::Native, false).unwrap();
    assert_eq!(
        read,
        json!({"type":"peers:inbox","request_id":read["request_id"],"direction":"incoming","newest":true,"before":0,"limit":20,"chat_id":"a"})
    );
    assert!(p.receive(&deck, &reply(&read, inbox()), now).is_none());
    assert!(matches!(p.data,Some(Data::Messages(ref items)) if items.is_empty()));
    (deck, p)
}

fn connection() -> Value {
    json!({"adapter":"grok-peer-bridge","bridge_only":true,"published":true,"guarded_delivery":true,
        "profile_id":"a".repeat(32),"items":[{"viewer_chat_id":"a","peer_id":"grok:demo",
        "session_id":"demo","binding_id":"session_demo","connection_epoch":9,"revision":3,"status":"connected",
        "mcp_ready":true,"delivery_mode":"inbox","preferred_delivery_mode":"agent_context_prompt",
        "review_id":"d".repeat(64),"automatic_wake_available":false,"live_ingress":false,"native_agent_origin":false}]})
}

fn status(now: Instant, body: Value) -> (Deck, Box<Panel>) {
    let (deck, mut p) = first_page(now);
    let read = p.act(&deck, Action::Show(Query::Bridge), now).unwrap();
    assert_eq!(read["type"], "peers:grok:status");
    assert!(p.receive(&deck, &reply(&read, body), now).is_none());
    (deck, p)
}

pub(crate) fn connected(now: Instant) -> (Deck, Box<Panel>) {
    status(now, connection())
}

fn saving(now: Instant) -> (Deck, Box<Panel>, Value, Value) {
    let (deck, mut p) = connected(now);
    assert!(p.act(&deck, Action::Confirm, now).is_none());
    assert!(p.act(&deck, Action::Review(0), now).is_none());
    assert!(p.reviewing().is_some());
    let write = p.act(&deck, Action::Confirm, now).unwrap();
    assert_eq!(
        write,
        json!({"type":"peers:grok:delivery","chat_id":"a","request_id":write["request_id"],
        "peer_id":"grok:demo","expected_profile_id":"a".repeat(32),"expected_connection_epoch":9,"expected_revision":3,
        "expected_review_id":"d".repeat(64),"expected_delivery_mode":"agent_context_prompt","delivery_mode":"inbox"})
    );
    let ack = reply(
        &write,
        json!({"viewer_chat_id":"a","peer_id":"grok:demo","profile_id":"a".repeat(32),
        "review_id":"d".repeat(64),"connection_epoch":9,"revision":5,"preferred_delivery_mode":"inbox",
        "delivery_mode":"inbox","automatic_wake_available":false,"live_ingress":false,"native_agent_origin":false}),
    );
    (deck, p, write, ack)
}

#[test]
fn delivery_changes_once_after_review_and_only_refreshes_confirmed_status() {
    let now = Instant::now();
    let (deck, mut p, write, ack) = saving(now);
    assert!(p.saving() && p.data.is_none() && p.act(&deck, Action::Confirm, now).is_none());
    let mut foreign = ack.clone();
    foreign["request_id"] = "earlier".into();
    assert!(p.receive(&deck, &foreign, now).is_none() && p.saving());
    let refresh = p.receive(&deck, &ack, now).unwrap();
    assert_ne!(refresh["request_id"], write["request_id"]);
    assert_eq!(refresh["type"], "peers:grok:status");
    assert!(p.receive(&deck, &ack, now).is_none());
    let mut verdict = connection();
    verdict["items"][0]["preferred_delivery_mode"] = "inbox".into();
    assert!(p.receive(&deck, &reply(&refresh, verdict), now).is_none());
    assert!(p.notice.contains("saved"));
    assert!(p.act(&deck, Action::Review(0), now).is_none() && p.reviewing().is_none());
}

#[test]
fn conflicting_duplicate_or_unverified_status_never_allows_saving() {
    let now = Instant::now();
    for (key, val) in [
        ("/guarded_delivery", Value::Null),
        ("/guarded_delivery", json!(1)),
        ("/profile_id", json!("A".repeat(32))),
        ("/items/0/binding_id", json!("session_other")),
        ("/items/0/connection_epoch", json!(0)),
        ("/items/0/viewer_chat_id", json!("b")),
        ("/items/0/revision", json!(-1)),
        ("/items/0/mcp_ready", json!(false)),
        ("/items/0/review_id", json!("d".repeat(63))),
        ("/items/0/automatic_wake_available", json!(true)),
        ("/items/0/preferred_delivery_mode", json!("inbox")),
        ("/items/0/live_ingress", json!(true)),
    ] {
        let mut body = connection();
        *body.pointer_mut(key).unwrap() = val;
        let (deck, mut p) = status(now, body);
        assert!(p.act(&deck, Action::Review(0), now).is_none());
        assert!(
            p.reviewing().is_none() && p.act(&deck, Action::Confirm, now).is_none(),
            "{key}"
        );
    }
    let mut body = connection();
    let row = &mut body["items"][0];
    row["status"] = "conflicted".into();
    row["connection_epoch"] = 0.into();
    row["mcp_ready"] = false.into();
    let (_, p) = status(now, body.clone());
    assert!(
        matches!(p.data,Some(Data::Bridge(b)) if b.rows[0].conflicted && !b.rows[0].editable())
    );
    let repeat = body["items"][0].clone();
    body["items"].as_array_mut().unwrap().push(repeat);
    assert!(status(now, body).1.data.is_none());
}

#[test]
fn ambiguous_or_refused_changes_discard_the_grant_and_never_replay() {
    let now = Instant::now();
    for (key, val) in [
        ("/operation", json!("list")),
        ("/chat_id", json!("b")),
        ("/result/connection_epoch", json!(8)),
        ("/result/revision", json!(3)),
        ("/result/profile_id", json!("c".repeat(32))),
        ("/result/review_id", json!("e".repeat(64))),
        ("/result/peer_id", json!("grok:other")),
        ("/result/automatic_wake_available", json!(true)),
        ("/result/delivery_mode", json!("agent_context_prompt")),
        ("/result/viewer_chat_id", json!("b")),
    ] {
        let (deck, mut p, _, mut ack) = saving(now);
        *ack.pointer_mut(key).unwrap() = val;
        assert!(p.receive(&deck, &ack, now).is_none());
        assert_eq!(p.notice, UNKNOWN);
        assert!(p.data.is_none() && p.act(&deck, Action::Confirm, now).is_none());
    }
    let (deck, mut p, _, mut ack) = saving(now);
    ack["ok"] = false.into();
    ack["error"] = json!({"commit_state":"not_committed","message":"untrusted"});
    assert!(p.receive(&deck, &ack, now).is_none() && p.notice.contains("wasn’t changed"));
    let (deck, mut p, _, ack) = saving(now);
    assert!(
        p.receive(&deck, &ack, now + Duration::from_secs(15))
            .is_none()
    );
    assert_eq!(p.notice, UNKNOWN);
    assert!(p.act(&deck, Action::Confirm, now).is_none());
}

#[test]
fn dismissal_timeout_and_chat_or_connection_change_clear_reviews() {
    let now = Instant::now();
    for i in 0..4 {
        let (mut deck, mut p) = connected(now);
        p.act(&deck, Action::Review(0), now);
        match i {
            0 => {
                p.act(&deck, Action::Cancel, now);
            }
            1 => p.tick(&deck, now + REVIEW),
            2 => deck.active = "b".into(),
            _ => {
                deck.online(6);
            }
        }
        assert!(p.act(&deck, Action::Confirm, now).is_none() && p.reviewing().is_none());
        if i > 0 {
            assert!(p.data.is_none());
        }
    }
}

fn message(n: u64) -> Value {
    json!({"message_id":format!("m{n}"),"sequence":n,"sender_peer_id":"chat:b","target_peer_id":"chat:a","content":"東京\n[link](bad)\u{202e}x","message_kind":"result"})
}

#[test]
fn inbox_and_history_cursors_preserve_exact_participants_and_order() {
    let now = Instant::now();
    let deck = session();
    let (mut p, cmd) = Panel::open(&deck, now, Runtime::Native, false).unwrap();
    let rows: Vec<_> = (2..=21).rev().map(message).collect();
    let mut first = inbox();
    first["cursor"] = 21.into();
    first["messages"] = rows.into();
    first["has_more"] = true.into();
    first["next_before"] = 2.into();
    assert!(p.receive(&deck, &reply(&cmd, first), now).is_none());
    assert!(matches!(&p.data,Some(Data::Messages(m)) if m[0].body=="東京\n[link](bad)�x"));
    let next = p.act(&deck, Action::Next, now).unwrap();
    assert_eq!(next["before"], 2);
    let mut last = inbox();
    last["messages"] = json!([message(1)]);
    last["cursor"] = 1.into();
    assert!(p.receive(&deck, &reply(&next, last), now).is_none());
    assert!(
        p.act(&deck, Action::Show(Query::history("chat:c")), now)
            .is_none()
    );
    let history = p
        .act(&deck, Action::Show(Query::history("chat:b")), now)
        .unwrap();
    assert_eq!(history["limit"], 21);
    let mut rows: Vec<_> = (1..=21).map(message).collect();
    rows[0]["sender_peer_id"] = "chat:a".into();
    rows[0]["target_peer_id"] = "chat:b".into();
    let page = json!({"peer_id":"chat:a","other_peer_id":"chat:b","cursor":21,"messages":rows});
    assert!(p.receive(&deck, &reply(&history, page), now).is_none());
    assert!(matches!(&p.data,Some(Data::Messages(m)) if m.len()==20 && m[0].sent && !m[1].sent));
    let cmd = p.act(&deck, Action::Next, now).unwrap();
    assert_eq!(cmd["after"], 20);
    assert_eq!(cmd["other_peer_id"], "chat:b");
}

#[test]
fn malformed_pages_and_unrelated_activity_cannot_change_the_current_chat() {
    let now = Instant::now();
    let (deck, mut p) = first_page(now);
    for (key, value) in [
        ("/peer_id", json!("chat:b")),
        ("/cursor", json!(0)),
        ("/messages/1/target_peer_id", json!("chat:c")),
        ("/messages/1/sequence", json!(3)),
        ("/messages/1/message_id", json!("m2")),
        ("/messages/1/sender_peer_id", json!("chat:a")),
    ] {
        let mut body = inbox();
        body["cursor"] = 2.into();
        body["messages"] = json!([message(2), message(1)]);
        *body.pointer_mut(key).unwrap() = value;
        let get = p.act(&deck, Action::Refresh, now).unwrap();
        assert!(
            p.receive(&deck, &reply(&get, body), now).is_none()
                && p.data.is_none()
                && p.notice == INVALID
        );
    }
    for owner in ["b", "a"] {
        let event =
            json!({"type":"peer:changed","chat_id":owner,"peer_id":format!("chat:{owner}")});
        assert!(p.receive(&deck, &event, now).is_none());
        assert_eq!(p.changed, owner == "a");
    }
}

#[test]
fn directory_pages_keep_the_filter_without_allowing_unlisted_history() {
    let now = Instant::now();
    let (deck, mut p) = first_page(now);
    let read = p
        .act(&deck, Action::Show(Query::directory("  文  ")), now)
        .unwrap();
    let items:Vec<_>=(0..20).map(|i|json!({"peer_id":format!("chat:{i}"),"chat_id":i.to_string(),"display_name":"文","kind":"variant_chat","status":"active"})).collect();
    let page = json!({"items":items,"has_more":true,"next_offset":20});
    p.receive(&deck, &reply(&read, page.clone()), now);
    assert!(
        p.act(&deck, Action::Show(Query::history("chat:outside")), now)
            .is_none()
    );
    let next = p.act(&deck, Action::Next, now).unwrap();
    assert_eq!(next["query"], "文");
    assert_eq!(next["offset"], 20);
    p.receive(
        &deck,
        &reply(&next, json!({"items":[],"has_more":false})),
        now,
    );
    let previous = p.act(&deck, Action::Back, now).unwrap();
    assert_eq!(previous["offset"], 0);
    let mut bad = page;
    bad["next_offset"] = 0.into();
    p.receive(&deck, &reply(&previous, bad), now);
    assert!(p.data.is_none());
}

#[test]
fn refreshed_and_reconnected_owners_cannot_confirm_an_earlier_review() {
    let now = Instant::now();
    let (mut deck, mut panel) = connected(now);
    panel.act(&deck, Action::Review(0), now);
    assert!(panel.reviewing().is_some());
    let status = panel.act(&deck, Action::Refresh, now).unwrap();
    assert!(panel.reviewing().is_none() && panel.data.is_none());
    let mut replacement = connection();
    replacement["items"][0]["review_id"] = "e".repeat(64).into();
    let latest = reply(&status, replacement);
    panel.receive(&deck, &latest, now);
    assert!(panel.act(&deck, Action::Confirm, now).is_none());
    panel.act(&deck, Action::Review(0), now);
    let write = panel.act(&deck, Action::Confirm, now).unwrap();
    assert_eq!(write["expected_review_id"], "e".repeat(64));
    deck.online(7);
    panel.tick(&deck, now);
    assert!(!panel.saving() && !panel.active(&deck));
    let (mut current, read) = Panel::open(&deck, now, Runtime::Native, false).unwrap();
    assert!(current.receive(&deck, &latest, now).is_none());
    assert!(current.waiting() && current.data.is_none());
    current.receive(&deck, &reply(&read, inbox()), now);
    assert!(matches!(current.data, Some(Data::Messages(_))));
    assert!(current.act(&deck, Action::Confirm, now).is_none());
}
