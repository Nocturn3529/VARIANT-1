use super::super::tests::render;
use super::*;

const SCHEMA: &str = "variant1.session-context-result.v1";

fn ready() -> Deck {
    let mut deck = Deck::default();
    deck.online(8);
    deck.active = "home".into();
    deck.chats.entry(deck.active.clone()).or_default().loaded = true;
    deck
}

pub(super) fn reply(request: &Value, data: Value) -> Value {
    json!({"type":"external-context:result","request_id":request["request_id"],"operation":request["operation"],
        "chat_id":"home","ok":true,"result":data})
}

fn views() -> Value {
    json!({"schema":SCHEMA,"items":[{"view_id":"saved","created_at":3.25,"source_chat_id":"home","child_id":""}],
        "has_more":true,"next_cursor":"cursor-2"})
}

fn view(id: &str) -> Value {
    json!({"schema":SCHEMA,"view_id":id,"counts":{"message":2,"cell":1,"snapshot":1}})
}

pub(super) fn opened() -> (Deck, Panel, Instant) {
    let d = ready();
    let now = Instant::now();
    let (mut p, initial) = Panel::open(&d, now).unwrap();
    assert_eq!(
        initial,
        json!({"type":"external-context:request","operation":"views","chat_id":"home",
        "request_id":initial["request_id"],"limit":25})
    );
    assert!(p.act(&d, Action::Review, now).is_none() && !p.reviewing);
    p.receive(&reply(&initial, views()), now);
    assert!(p.views.is_some());
    (d, p, now)
}

pub(super) fn selected() -> (Deck, Panel, Instant) {
    let (d, mut p, now) = opened();
    let id = p.act(&d, Action::Open(0), now).unwrap();
    assert_eq!(id["operation"], "status");
    assert_eq!(id["view_id"], "saved");
    p.receive(&reply(&id, view("saved")), now);
    assert_eq!(p.selected.as_ref().unwrap().counts, [2, 1, 1]);
    (d, p, now)
}

fn entries() -> Value {
    json!({"schema":SCHEMA,"view_id":"saved","items":[{"kind":"message","source_chat_id":"home",
            "source_id":"message:a","ordinal":0,"preview":"🦉 Γειά"}],"has_more":true,"next_cursor":1})
}

#[test]
fn no_automatic_save_or_follow_up_even_after_review_and_refresh() {
    for refresh in [false, true] {
        let (d, mut p, now) = if refresh { selected() } else { opened() };
        assert!(p.act(&d, Action::Save, now).is_none());
        assert!(p.act(&d, Action::Review, now).is_none() && p.reviewing);
        assert!(p.act(&d, Action::Cancel, now).is_none() && !p.reviewing);
        assert!(p.act(&d, Action::Save, now).is_none());
        p.act(&d, Action::Review, now);
        let request = p.act(&d, Action::Save, now).unwrap();
        let mut expected = json!({"type":"external-context:request","chat_id":"home","request_id":request["request_id"],"operation":"capture"});
        if refresh {
            expected["operation"] = json!("refresh");
            expected["view_id"] = json!("saved");
        }
        assert_eq!(request, expected);
        assert!(p.act(&d, Action::Save, now).is_none());
        let result = reply(&request, json!({"view_id":"new","status":view("new")}));
        p.receive(&result, now);
        assert!(p.pending.is_none() && p.records.is_none());
        assert_eq!(p.selected.as_ref().unwrap().id, "new");
        assert!(p.act(&d, Action::Save, now).is_none());
        p.act(&d, Action::Back, now);
        assert_eq!(p.views.as_ref().unwrap().rows[0].0, "saved");
    }
}

#[test]
fn only_correlated_home_chat_views_in_descending_order() {
    let (d, mut p, now) = opened();
    let older = p.act(&d, Action::Older, now).unwrap();
    assert_eq!(older["after"], "cursor-2");
    let data = json!({"schema":SCHEMA,"items":[{"view_id":"old","created_at":1.,"source_chat_id":"home","child_id":""}],
        "has_more":false,"next_cursor":null});
    let mut stale = reply(&older, data.clone());
    stale["request_id"] = json!("different");
    p.receive(&stale, now);
    assert!(p.pending.is_some());
    p.receive(&reply(&older, data), now);
    assert_eq!(p.views.as_ref().unwrap().rows[0].0, "old");
    assert!(p.act(&d, Action::Older, now).is_none());
    for (path, value) in [
        ("/items/0/child_id", json!("child")),
        ("/items/0/source_chat_id", json!("other")),
        ("/items/0/view_id", json!("bad\nid")),
        ("/items/0/created_at", json!(-1)),
        ("/next_cursor", Value::Null),
        ("/schema", json!("bad")),
    ] {
        let mut bad = views();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(Views::parse(&bad, "home", None, None).is_none());
    }
    assert!(Views::parse(&views(), "home", None, p.views.as_ref()).is_none());
}

#[test]
fn unknown_save_retires_confirmation_and_never_repeats() {
    for i in 0..6 {
        let (d, mut p, now) = selected();
        p.act(&d, Action::Review, now);
        let cmd = p.act(&d, Action::Save, now).unwrap();
        let mut ack = reply(&cmd, json!({"view_id":"new","status":view("new")}));
        match i {
            0 => ack["result"]["status"]["view_id"] = json!("other"),
            1 => ack["chat_id"] = json!("child"),
            2 => ack["operation"] = json!("capture"),
            3 => ack["ok"] = json!(false),
            4 => p.expire(now + TIMEOUT),
            _ => assert!(p.failed(&cmd)),
        }
        p.receive(&ack, now);
        assert_eq!(p.notice, UNKNOWN);
        assert!(p.pending.is_none() && !p.reviewing && p.selected.is_none() && p.views.is_none());
        assert!(p.act(&d, Action::Review, now).is_none());
        assert!(p.act(&d, Action::Save, now).is_none());
        assert_eq!(p.act(&d, Action::List, now).unwrap()["operation"], "views");
    }
}

#[test]
fn reads_and_search_use_only_the_selected_page_and_filter() {
    let (d, mut p, now) = selected();
    let read = p.act(&d, Action::Page(false), now).unwrap();
    assert_eq!(
        read,
        json!({"type":"external-context:request","request_id":read["request_id"],"operation":"read",
        "chat_id":"home","view_id":"saved","kind":"","limit":25,"after":0})
    );
    p.receive(&reply(&read, entries()), now);
    assert!(p.act(&d, Action::Expand(0, "source"), now).is_none());
    let next = p.act(&d, Action::Next, now).unwrap();
    assert_eq!(next["after"], 1);
    assert_ne!(next["request_id"], read["request_id"]);
    p.receive(&reply(&next, entries()), now);
    assert_eq!(p.notice, UNAVAILABLE);
    for query in [" ".to_string(), "a\nb".to_string(), "x".repeat(1001)] {
        p.query = query;
        assert!(p.act(&d, Action::Page(true), now).is_none());
    }
    p.kind = "cell";
    p.query = "  Δείγμα Ω  ".into();
    let search = p.act(&d, Action::Page(true), now).unwrap();
    assert_eq!(search["operation"], "search");
    assert_eq!(search["query"], "Δείγμα Ω");
    assert_eq!(search["kind"], "cell");
    assert_eq!(search["after"], 0);
    p.receive(
        &reply(
            &search,
            json!({"schema":SCHEMA,"view_id":"saved","items":[{"kind":"cell","source_id":"cell:1",
        "source_chat_id":"home","ordinal":2,"snippet":"script","match_offset":17}],
        "cell_search_incomplete_count":1,"has_more":false,"next_cursor":null}),
        ),
        now,
    );
    let page = p.records.as_ref().unwrap();
    assert_eq!(page.incomplete, 1);
    assert_eq!(page.records[0].offset, Some(17));
    assert!(p.act(&d, Action::Expand(0, "execute"), now).is_none());
    for part in ["source", "result", "text", "output"] {
        let cmd = p.act(&d, Action::Expand(0, part), now).unwrap();
        assert_eq!(cmd["part"], part);
        assert_eq!(cmd["source_id"], "cell:1");
        assert!(p.failed(&cmd));
    }
}

#[test]
fn mismatched_rows_and_unsafe_pagination_are_rejected() {
    let (_, p, _) = selected();
    let filter = Filter {
        kind: "",
        query: None,
    };
    for (path, value) in [
        ("/view_id", json!("other")),
        ("/items/0/source_chat_id", json!("other")),
        ("/items/0/kind", json!("export")),
        ("/items/0/ordinal", json!(5)),
        ("/items/0/preview", json!("🦉".repeat(601))),
        ("/next_cursor", json!(0)),
        ("/has_more", json!(false)),
    ] {
        let mut bad = entries();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(
            Records::parse(
                &bad,
                "home",
                p.selected.as_ref().unwrap(),
                filter.clone(),
                0
            )
            .is_none()
        );
    }
}

#[test]
fn expansion_preserves_exact_scalar_boundaries_and_source_identity() {
    let (d, mut p, now) = selected();
    let read = p.act(&d, Action::Page(false), now).unwrap();
    p.receive(&reply(&read, entries()), now);
    let cmd = p.act(&d, Action::Expand(0, "result"), now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"external-context:request","request_id":cmd["request_id"],"operation":"expand",
        "chat_id":"home","view_id":"saved","source_id":"message:a","part":"result","offset":0,"max_chars":12000})
    );
    let mut data = json!({"schema":SCHEMA,"view_id":"saved","source":{"source_id":"message:a","kind":"message","source_chat_id":"home"},
        "text":"𝌆".repeat(12000),"offset":0,"total_chars":12003,"has_more":true,"next_offset":12000,"offset_unit":"Unicode characters"});
    let beginning = data.clone();
    p.receive(&reply(&cmd, data.clone()), now);
    assert!(p.detail.is_some());
    assert!(p.act(&d, Action::PreviousText, now).is_none());
    data["text"] = json!("अe\u{301}");
    data["offset"] = json!(12000);
    data["has_more"] = json!(false);
    data["next_offset"] = Value::Null;
    for (path, value) in [
        ("/source/source_chat_id", json!("other")),
        ("/source/source_id", json!("message:b")),
        ("/offset_unit", json!("bytes")),
        ("/offset", json!(12001)),
        ("/next_offset", json!(12004)),
        ("/total_chars", json!(12004)),
    ] {
        let mut bad = data.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let next = p.act(&d, Action::Continue, now).unwrap();
        p.receive(&reply(&next, bad), now);
        assert_eq!(p.detail.as_ref().unwrap().offset, 0);
    }
    let next = p.act(&d, Action::Continue, now).unwrap();
    assert_eq!(next["offset"], 12000);
    p.receive(&reply(&next, data), now);
    assert_eq!(p.detail.as_ref().unwrap().text, "अe\u{301}");
    assert!(p.act(&d, Action::Continue, now).is_none());
    let prev = p.act(&d, Action::PreviousText, now).unwrap();
    assert_eq!(prev["offset"], 0);
    assert_eq!(prev["source_id"], cmd["source_id"]);
    p.receive(&reply(&prev, beginning), now);
    assert_eq!(p.detail.as_ref().unwrap().next, Some(CHUNK));
}

#[test]
fn previous_page_reuses_verified_boundary_and_never_advances_on_bad_reply() {
    let (d, mut p, now) = selected();
    let first = p.act(&d, Action::Page(false), now).unwrap();
    p.receive(&reply(&first, entries()), now);
    assert!(p.act(&d, Action::Previous, now).is_none());
    let second = p.act(&d, Action::Next, now).unwrap();
    let mut page = entries();
    page["items"][0]["ordinal"] = 1.into();
    page["items"][0]["source_id"] = "message:b".into();
    page["has_more"] = false.into();
    page["next_cursor"] = Value::Null;
    p.receive(&reply(&second, page), now);
    assert_eq!(p.previous, vec![0]);
    let back = p.act(&d, Action::Previous, now).unwrap();
    assert_eq!(back["after"], 0);
    let mut bad = entries();
    bad["view_id"] = "other".into();
    p.receive(&reply(&back, bad), now);
    assert_eq!(p.previous, vec![0]);
    let retry = p.act(&d, Action::Previous, now).unwrap();
    p.receive(&reply(&retry, entries()), now);
    assert!(p.previous.is_empty());
    assert_eq!(p.records.as_ref().unwrap().cursor, Some(1));
}

#[test]
fn manual_child_needs_a_verified_view_list_for_this_owner_before_capture() {
    let (d, mut p, now) = opened();
    for id in ["  ", "bad\nid", "bad\u{202e}id", &"x".repeat(513)] {
        p.child_id = id.into();
        assert!(p.act(&d, Action::EnterChild, now).is_none());
    }
    p.child_id = " agent ".into();
    let get = p.act(&d, Action::EnterChild, now).unwrap();
    assert_eq!(get["chat_id"], "home");
    assert_eq!(get["child_id"], "agent");
    assert_eq!(get["operation"], "views");
    assert!(p.views.is_none() && p.child_id.is_empty());
    p.receive(&reply(&get, views()), now);
    assert!(p.views.is_none());
    assert!(p.act(&d, Action::Review, now).is_none() && !p.reviewing);
    let retry = p.act(&d, Action::List, now).unwrap();
    p.receive(&reply(&retry, child_views()), now);
    assert!(p.views.is_some());
}

#[test]
fn navigation_and_disconnect_clear_access_before_decision() {
    for reason in 0..3 {
        let (mut d, mut p, now) = opened();
        p.act(&d, Action::Review, now);
        match reason {
            0 => d.active = "other".into(),
            1 => d.epoch += 1,
            _ => d.chats.get_mut("home").unwrap().loaded = false,
        }
        assert!(!p.current(&d));
        assert!(p.act(&d, Action::Save, now).is_none());
    }
}

#[test]
fn compact_panel_requires_separate_confirmation_and_explains_trial_storage() {
    for width in [280., 590.] {
        let (d, mut p, now) = opened();
        let ctx = Context::default();
        let draw = |p: &mut Panel, hit| {
            render(&ctx, hit, width, |ui| {
                p.draw(ui, &d, true, &mut sidebar::Manager::default(), now)
            })
        };
        let (labels, cmd) = draw(&mut p, None);
        assert!(cmd.is_none() && labels.contains_key("Open"));
        assert!(draw(&mut p, Some(labels["Capture view…"])).1.is_none());
        let (labels, cmd) = draw(&mut p, None);
        assert!(cmd.is_none() && labels.contains_key("The new view stays in the trial copy."));
        assert!(draw(&mut p, Some(labels["Back"])).1.is_none());
        assert!(!p.reviewing && p.pending.is_none());
    }
}

fn child_views() -> Value {
    let mut rows = views();
    rows["items"][0]["child_id"] = json!("agent");
    rows["items"][0]["source_chat_id"] = json!("childchat_kept");
    rows
}

fn child_status() -> Value {
    let mut status = view("saved");
    status["counts"] = json!({"cell":1});
    status["watermarks"] = json!({"source_chat_id":"childchat_kept"});
    status
}

pub(super) fn agent_selected() -> (Deck, Panel, Instant) {
    let (d, mut p, now) = opened();
    let request = p.act(&d, Action::Children, now).unwrap();
    assert_eq!(request["operation"], "children");
    assert!(request.get("child_id").is_none());
    let roster = json!({"items":[{"child_id":"agent", "name":"Research", "deletion_state":""}],"truncated":false});
    p.receive(&reply(&request, roster), now);
    let request = p.act(&d, Action::Source(Some(0)), now).unwrap();
    assert!(p.views.is_none());
    assert_eq!(request["operation"], "views");
    assert_eq!(request["chat_id"], "home");
    assert_eq!(request["child_id"], "agent");
    p.receive(&reply(&request, child_views()), now);
    let request = p.act(&d, Action::Open(0), now).unwrap();
    assert_eq!(request["child_id"], "agent");
    p.receive(&reply(&request, child_status()), now);
    assert_eq!(p.selected.as_ref().unwrap().source, "childchat_kept");
    (d, p, now)
}

#[test]
fn child_context_is_scoped_to_the_selected_agent_across_reads_and_review() {
    let (d, mut p, now) = agent_selected();
    let request = p.act(&d, Action::Page(false), now).unwrap();
    assert_eq!(request["child_id"], "agent");
    p.receive(&reply(&request, entries()), now);
    assert!(p.records.is_none());
    let request = p.act(&d, Action::Page(false), now).unwrap();
    let mut page = entries();
    page["items"][0]["source_chat_id"] = json!("childchat_kept");
    page["items"][0]["kind"] = json!("cell");
    page["has_more"] = json!(false);
    page["next_cursor"] = Value::Null;
    p.receive(&reply(&request, page), now);
    assert!(p.records.is_some());
    assert!(p.act(&d, Action::Source(None), now).is_none());
    assert!(p.act(&d, Action::Review, now).is_none() && p.reviewing);
    assert!(p.act(&d, Action::Source(None), now).is_none());
    let save = p.act(&d, Action::Save, now).unwrap();
    assert_eq!(save["operation"], "refresh");
    assert_eq!(save["child_id"], "agent");
    let mut wrong = child_status();
    wrong["watermarks"]["source_chat_id"] = json!("childchat_other");
    wrong["view_id"] = json!("fresh");
    p.receive(
        &reply(&save, json!({"view_id":"fresh","status":wrong})),
        now,
    );
    assert!(p.selected.is_none() && p.views.is_none());
    assert_eq!(p.notice, UNKNOWN);
    let request = p.act(&d, Action::Source(None), now).unwrap();
    assert!(request.get("child_id").is_none());
    p.receive(&reply(&request, child_views()), now);
    assert!(p.views.is_none());
}

#[test]
fn child_roster_refuses_duplicate_identifiers_or_uncertain_deletion() {
    let row = json!({"child_id":"agent","name":"Agent","deletion_state":""});
    for items in [
        json!([row, row]),
        json!([{"child_id":"agent","deletion_state":"deleted"}]),
        json!([{"child_id":"agent"}]),
    ] {
        assert!(owners::Roster::parse(&json!({"items":items,"truncated":false})).is_none());
    }
}
