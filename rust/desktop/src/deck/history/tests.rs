use super::*;

fn meta(start: usize, end: usize, total: usize, token: char) -> Value {
    let before = (start > 0).then(|| token.to_string().repeat(48));
    json!({"schema":SCHEMA,"start":start,"end":end,"total":total,"has_before":start>0,"before":before})
}

fn row(index: usize) -> Value {
    json!({"node_id":format!("m{index}"),"ts":1.25,"text":format!("Line {index}"),"role":if index.is_multiple_of(2) {"user"}else{"assistant"}})
}

fn session() -> Value {
    json!({"type":"chat:session","session":{"id":"a","messages":[row(3),row(4)],"runtime":{"active_run_id":""},"model_route":{"model":"demo"}},"history_page":meta(3,5,5,'a')})
}

fn active() -> Deck {
    let mut d = Deck::default();
    d.recovery.native = true;
    d.online(7);
    d.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"},{"id":"b"}]}));
    d.ingest(session());
    d.chats.get_mut("a").unwrap().draft = "My own draft".to_string();
    d
}

fn earlier(deck: &mut Deck) -> Value {
    let cmd = deck
        .history_action(Action::Earlier, Instant::now())
        .unwrap();
    assert_eq!(cmd["type"], "chat:history:before");
    assert_eq!(cmd.as_object().unwrap().len(), 4);
    assert_eq!(cmd["session_id"], "a");
    assert_eq!(cmd["request_id"].as_str().unwrap().len(), 36);
    cmd
}

fn answer(cmd: &Value) -> Value {
    json!({"type":"chat:history:page","ok":true,"request_id":cmd["request_id"],"before":cmd["before"],
        "session_id":"a","history_page":meta(1,3,5,'b'),"messages":[row(1),row(2)]})
}

#[test]
fn older_pages_are_read_only_and_leave_latest_draft_and_context_alone() {
    let mut d = active();
    let route = d.chats["a"].route.clone();
    let status = d.history_header(Instant::now()).unwrap();
    assert!(status.earlier && !status.waiting && !status.viewing);
    assert_eq!(status.label, "4–5 of 5");
    let cmd = earlier(&mut d);
    assert_eq!(cmd["before"], "a".repeat(48));
    for action in [Action::Earlier, Action::Latest, Action::Reload] {
        assert!(d.history_action(action, Instant::now()).is_none());
    }
    let mut first = answer(&cmd);
    first["messages"][1]["text"] = "".into();
    first["messages"][1]["attachments"] = json!([{"name":"Draft.txt","kind":"text"}]);
    assert!(d.ingest(first.clone()).is_empty());
    let (lines, start) = d.earlier_lines().unwrap();
    assert_eq!(start, 1);
    assert_eq!(lines[0].text, "Line 1");
    assert_eq!(lines[1].chips.len(), 1);
    let next = earlier(&mut d);
    assert_ne!(next["request_id"], cmd["request_id"]);
    assert_eq!(next["before"], "b".repeat(48));
    assert!(d.ingest(first).is_empty());
    assert!(d.history_header(Instant::now()).unwrap().waiting);
    let mut oldest = answer(&next);
    oldest["history_page"] = meta(0, 1, 5, '0');
    oldest["messages"] = json!([{"node_id":"m0","role":"user","ts":0,"content_omitted":true,"text":"Message too large for this view."}]);
    assert!(d.ingest(oldest).is_empty());
    let status = d.history_header(Instant::now()).unwrap();
    assert!(status.viewing && !status.earlier);
    assert!(d.earlier_lines().unwrap().0[0].omitted);
    assert!(d.history_action(Action::Earlier, Instant::now()).is_none());
    assert_eq!(d.history_total(), Some(5));
    assert_eq!(
        d.history_action(Action::Latest, Instant::now()),
        Some(json!({"type":"chat:session:get","id":"a"}))
    );
    assert!(d.earlier_lines().is_none());
    d.ingest(session());
    let chat = &d.chats["a"];
    assert_eq!(chat.lines.len(), 2);
    assert_eq!(chat.lines[0].text, "Line 3");
    assert_eq!(chat.route, route);
    assert_eq!(chat.draft, "My own draft");
    assert!(chat.pending.is_none());
}

#[test]
fn a_page_requires_the_same_view_request_range_and_cursor() {
    let mut d = active();
    let cmd = earlier(&mut d);
    for key in ["session_id", "request_id"] {
        let mut bad = answer(&cmd);
        bad[key] = "other".into();
        assert!(d.ingest(bad).is_empty());
        assert!(d.history_header(Instant::now()).unwrap().waiting);
    }
    d.ingest(answer(&cmd));
    assert!(d.earlier_lines().is_some());
    for (key, val) in [
        ("/history_page/schema", json!("another")),
        ("/before", json!("d".repeat(48))),
        ("/history_page/before", json!("a".repeat(48))),
        ("/history_page/before", json!("A".repeat(48))),
        ("/history_page/start", json!(2)),
        ("/history_page", meta(0, 2, 5, '0')),
        ("/history_page/total", json!(6)),
        ("/history_page/has_before", json!(false)),
        ("/messages/0/node_id", json!("m2")),
        ("/messages/0/role", json!("tool")),
        ("/messages/1/ts", json!("bad")),
        ("/messages/0/text", json!(null)),
        (
            "/messages/0",
            json!({"node_id":"i","role":"user","ts":0,"content_omitted":true,"text":"Message too large for this view.","attachments":[]}),
        ),
        ("/messages/0/text", json!("x".repeat(LIMIT))),
    ] {
        let mut d = active();
        let mut bad = answer(&earlier(&mut d));
        *bad.pointer_mut(key).unwrap() = val;
        assert!(d.ingest(bad).is_empty());
        assert!(d.earlier_lines().is_none());
        assert!(d.history_header(Instant::now()).unwrap().stale, "{key}");
        assert!(d.history_action(Action::Earlier, Instant::now()).is_none());
    }
}

#[test]
fn legacy_and_small_sessions_stay_quiet_and_limits_are_enforced() {
    let mut d = active();
    for info in [Value::Null, meta(0, 2, 2, '0')] {
        let mut packet = session();
        packet["history_page"] = info;
        d.ingest(packet);
        assert!(d.history_header(Instant::now()).is_none());
    }
    let msgs = Value::Array((0..1001).map(row).collect());
    assert!(Page::parse(&meta(1, 1002, 1002, 'a'), &msgs, None, &Value::Null).is_none());
    let current = Page::parse(
        &meta(101, 102, 102, 'a'),
        &json!([row(101)]),
        None,
        &Value::Null,
    )
    .unwrap();
    let msgs = Value::Array((0..101).map(row).collect());
    assert!(Page::parse(&meta(0, 101, 102, '0'), &msgs, Some(&current), &Value::Null).is_none());
    d.recovery.native = false;
    d.ingest(session());
    assert!(d.history_header(Instant::now()).is_none());
}

#[test]
fn invalidated_replies_cannot_replace_newer_or_unrelated_chat_views() {
    for cause in [
        "append",
        "switch",
        "submit",
        "offline",
        "reconnect",
        "refresh",
        "timeout",
        "failure",
        "stale",
        "unavailable",
        "ownership",
    ] {
        let mut d = active();
        let cmd = earlier(&mut d);
        let reply = answer(&cmd);
        match cause {
            "append" => {
                d.ingest(json!({"type":"chat:appended","session_id":"a"}));
            }
            "switch" => {
                d.navigate(Some("b")).unwrap();
            }
            "submit" => {
                assert_eq!(d.submit().unwrap()["text"], "My own draft");
            }
            "offline" => d.offline(),
            "reconnect" => {
                d.online(8);
            }
            "refresh" => {
                d.ingest(session());
            }
            "timeout" => {
                assert!(d.history_header(Instant::now() + TTL).unwrap().stale);
            }
            "failure" => d.failed_send(&cmd),
            "ownership" => {
                d.ingest(json!({"type":"error","session_id":"a","request_id":cmd["request_id"],"error":"window_not_owner"}));
            }
            _ => {
                let mut bad = reply.clone();
                bad["ok"] = false.into();
                bad["error"] = format!("history_{cause}").into();
                assert!(d.ingest(bad).is_empty());
            }
        }
        assert!(d.ingest(reply).is_empty());
        assert!(d.earlier_lines().is_none(), "{cause}");
        if !matches!(
            cause,
            "refresh" | "switch" | "submit" | "offline" | "reconnect"
        ) {
            assert!(d.history_header(Instant::now()).unwrap().stale, "{cause}");
            assert!(d.history_action(Action::Earlier, Instant::now()).is_none());
            let get = d.history_action(Action::Reload, Instant::now()).unwrap();
            assert_eq!(get, json!({"type":"chat:session:get","id":"a"}));
            d.failed_send(&get);
            assert!(d.history_header(Instant::now()).unwrap().stale);
        }
    }
}
