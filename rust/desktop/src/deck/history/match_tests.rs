use super::*;

fn current(long: bool) -> Value {
    let start = if long { 4 } else { 0 };
    json!({"type":"chat:session",
        "session":{"id":"a","model_route":{"model":"demo"},"messages":[
            {"node_id":"m5","text":"latest","role":"assistant","ts":5.0}]},
        "history_page":{"schema":SCHEMA,"start":start,"end":start+1,"total":start+1,"has_before":long,
            "before":long.then(|| "d".repeat(48))}})
}

fn found(long: bool) -> Deck {
    let mut d = Deck::default();
    d.recovery.native = true;
    d.online(7);
    d.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"},{"id":"b"}]}));
    d.ingest(current(long));
    d.chats.get_mut("a").unwrap().draft = "Keep this draft".into();
    let cmd = crate::library::tests::search(&mut d.library, "  green  ");
    assert!(
        d.ingest(
            json!({"type":"chat:search:results","request_id":cmd["request_id"],"query":"green",
        "items":[{"kind":"message","session_id":"a","branch_id":"branch","node_id":"m2",
            "role":"user","ts":2.0,"snippet":"green 大阪"}]})
        )
        .is_empty()
    );
    d
}

fn open(d: &mut Deck, now: Instant) -> Value {
    assert!(d.history_header(now).unwrap().offer_match);
    let cmd = d.history_action(Action::ViewMatch, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"chat:history:around","session_id":"a","node_id":"m2",
        "query":"green","expected_branch_id":"branch","request_id":cmd["request_id"]})
    );
    assert_eq!(cmd["request_id"].as_str().unwrap().len(), 36);
    assert!(d.history_action(Action::ViewMatch, now).is_none());
    assert!(d.history_action(Action::Earlier, now).is_none());
    assert!(d.history_header(now).unwrap().waiting);
    cmd
}

#[test]
fn rejected_local_send_clears_only_the_matching_history_request() {
    use crate::transport::Link;
    for action in [Action::ViewMatch, Action::Earlier] {
        let now = Instant::now();
        let mut deck = found(true);
        let cmd = deck.history_action(action, now).unwrap();
        let mut stale = cmd.clone();
        stale["request_id"] = "old".into();
        Link::send_history(None, &mut deck, stale);
        assert!(deck.history_header(now).unwrap().waiting);
        Link::send_history(None, &mut deck, cmd);
        assert!(!deck.history_header(now).unwrap().waiting);
        assert_eq!(deck.chats["a"].draft, "Keep this draft");
    }
}

fn reply(cmd: &Value) -> Value {
    let messages: Vec<_> = (0..5)
        .map(|i| {
            let text = if i == 2 { "green 大阪" } else { "other" };
            let offset = if i == 2 { 6300 } else { 0 };
            json!({"node_id":format!("m{i}"),"role":"user","ts":i,"text":text,
            "text_offset":offset,"text_total_chars":offset+text.chars().count()})
        })
        .collect();
    json!({"type":"chat:history:window","request_id":cmd["request_id"],"session_id":"a",
        "branch_id":"branch","node_id":"m2","has_before":true,"has_after":true,"messages":messages})
}

#[test]
fn view_and_close_are_read_only_and_leave_the_existing_history_cursor_usable() {
    let now = Instant::now();
    for long in [true, false] {
        let mut deck = found(long);
        let previous = deck.current().unwrap().route.clone();
        let cmd = open(&mut deck, now);
        let result = reply(&cmd);
        assert!(deck.ingest(result.clone()).is_empty());
        let window = deck.match_window().unwrap();
        assert!(window.before && window.after && window.rows.len() == 5 && window.focus == 2);
        let selected = &window.rows[window.focus];
        assert_eq!(selected.text, "green 大阪");
        assert_eq!((selected.offset, selected.total), (6300, 6308));
        assert!(deck.history_header(now).unwrap().inspecting);
        assert!(deck.history_action(Action::CloseMatch, now).is_none());
        assert!(deck.ingest(result).is_empty() && deck.match_window().is_none());
        let c = deck.current().unwrap();
        assert_eq!(c.draft, "Keep this draft");
        assert!(c.pending.is_none() && c.lines.len() == 1 && c.lines[0].text == "latest");
        assert_eq!(c.route, previous);
        assert_eq!(deck.history_header(now).unwrap().earlier, long);
        if long {
            let page = deck.history_action(Action::Earlier, now).unwrap();
            assert_eq!(page["before"], "d".repeat(48));
            assert!(deck.history_action(Action::ViewMatch, now).is_none());
        }
    }
}

#[test]
fn a_match_rejects_wrong_identity_non_display_roles_and_inconsistent_windows() {
    for (path, value) in [
        ("/branch_id", json!("branch2")),
        ("/node_id", json!("other")),
        ("/session_id", json!("b")),
        ("/messages/2/node_id", json!("missing")),
        ("/messages/2/role", json!("assistant")),
        ("/messages/2/ts", json!(3)),
        ("/messages/3/node_id", json!("m1")),
        ("/messages/1/role", json!("system")),
        ("/messages/4/text", json!(false)),
        ("/messages/2/text_total_chars", json!(6307)),
        ("/messages/2/text_offset", json!(u64::MAX)),
        ("/has_before", json!("true")),
        ("/has_after", Value::Null),
        ("/messages", json!([])),
    ] {
        let mut d = found(true);
        let now = Instant::now();
        let cmd = open(&mut d, now);
        let mut packet = reply(&cmd);
        *packet.pointer_mut(path).unwrap() = value;
        assert!(d.ingest(packet).is_empty());
        assert!(d.match_window().is_none(), "{path}");
        let header = d.history_header(now).unwrap();
        assert!(
            header.inspecting && !header.waiting && header.label.contains("unavailable"),
            "{path}"
        );
        assert!(d.ingest(reply(&cmd)).is_empty() && d.match_window().is_none());
        assert!(d.history_action(Action::CloseMatch, now).is_none());
        assert!(d.history_header(now).unwrap().earlier);
    }
}

#[test]
fn unicode_excerpt_bounds_and_partial_pages_use_character_counts() {
    for len in [4096, 4097] {
        let mut d = found(false);
        let cmd = open(&mut d, Instant::now());
        let mut msg = reply(&cmd);
        let mut row = msg["messages"][2].clone();
        row["text"] = "研".repeat(len).into();
        row["text_total_chars"] = (6300 + len).into();
        msg["messages"] = json!([row]);
        msg["has_before"] = false.into();
        msg["has_after"] = false.into();
        d.ingest(msg);
        assert_eq!(d.match_window().is_some(), len == 4096);
    }
}

#[test]
fn match_changes_timeouts_and_rejections_never_reactivate_a_late_response() {
    let now = Instant::now();
    for case in [
        "query",
        "switch",
        "turn",
        "refresh",
        "reconnect",
        "submit",
        "close",
        "timeout",
        "failed",
        "error",
        "missing",
        "offline",
    ] {
        let mut d = found(true);
        let cmd = open(&mut d, now);
        let mut unrelated = reply(&cmd);
        unrelated["request_id"] = "wrong".into();
        assert!(d.ingest(unrelated).is_empty() && d.history_header(now).unwrap().waiting);
        match case {
            "query" => d.library.query = "different".into(),
            "switch" => {
                d.navigate(Some("b")).unwrap();
            }
            "turn" => {
                d.ingest(json!({"type":"chat:appended","session_id":"a"}));
            }
            "refresh" => {
                d.ingest(current(true));
            }
            "reconnect" => {
                d.online(8);
            }
            "submit" => {
                assert_eq!(d.submit().unwrap()["text"], "Keep this draft");
            }
            "close" => {
                assert!(d.history_action(Action::CloseMatch, now).is_none());
            }
            "timeout" => {
                assert!(!d.history_header(now + TTL).unwrap().waiting);
            }
            "failed" => {
                d.failed_send(&cmd);
            }
            "error" => {
                assert!(
                    d.ingest(
                        json!({"type":"error","request_id":cmd["request_id"],"session_id":"a",
                "error":"handler_failed:chat:history:around"})
                    )
                    .is_empty()
                );
            }
            "missing" => {
                let mut msg = reply(&cmd);
                msg["error"] = "history_node_unavailable".into();
                msg["messages"] = json!([]);
                assert!(d.ingest(msg).is_empty());
            }
            _ => d.offline(),
        }
        assert!(d.ingest(reply(&cmd)).is_empty());
        assert!(d.match_window().is_none(), "{case}");
    }
}

#[test]
fn cycle_hits_preserves_draft_and_ignores_prior_inspection_replies() {
    let now = Instant::now();
    let mut deck = found(false);
    let cmd = crate::library::tests::search(&mut deck.library, "again");
    deck.ingest(json!({"type":"chat:search:results","request_id":cmd["request_id"],"query":"again",
        "items":[
            {"kind":"message","session_id":"a","branch_id":"x","node_id":"a1","role":"user","ts":1.0,"snippet":"again one"},
            {"kind":"message","session_id":"b","branch_id":"main","node_id":"b1","role":"assistant","ts":1.0,"snippet":"again b"},
            {"kind":"message","session_id":"a","branch_id":"y","node_id":"a2","role":"assistant","ts":2.0,"snippet":"again two"},
            {"kind":"message","session_id":"a","branch_id":"y","node_id":"a2","role":"assistant","ts":2.0,"snippet":"again two"}
        ]}));
    assert_eq!(deck.library.match_position("a"), Some((0, 2)));
    assert_eq!(deck.library.match_position("b"), Some((0, 1)));
    let prior = deck.history_action(Action::ViewMatch, now).unwrap();
    assert_eq!(prior["node_id"], "a1");
    deck.history_action(Action::CloseMatch, now);
    assert!(deck.library.step_match("a", true));
    let current = deck.history_action(Action::ViewMatch, now).unwrap();
    assert_eq!(current["node_id"], "a2");
    assert_eq!(current["expected_branch_id"], "y");
    assert_ne!(current["request_id"], prior["request_id"]);
    deck.ingest(json!({"type":"chat:history:window","session_id":"a","request_id":prior["request_id"],"ok":false}));
    assert!(deck.history_header(now).unwrap().waiting);
    assert_eq!(deck.chats["a"].draft, "Keep this draft");
    deck.library.reset_search();
    assert!(deck.history_header(now).is_none());
    assert!(!deck.library.step_match("a", true));
}
