use super::*;
use crate::deck::attachments::File;

fn session(id: &str) -> Value {
    json!({"type":"chat:session","inline_attachments":true,"draft_mentions":true,
        "session":{"id":id,"messages":[],"runtime":{"active_run_id":""}}})
}

pub(super) fn ready() -> Deck {
    let mut d = Deck::default();
    d.recovery.native = true;
    d.online(1);
    d.mention_owner = true;
    d.session_delete_review = true;
    d.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a","title":"Active"},{"id":"b","title":"Design"}]}));
    d.ingest(session("a"));
    assert!(d.can_mention());
    d
}

fn peer(id: &str) -> Value {
    json!({"peer_id":format!("chat:{id}"),"chat_id":id,"display_name":"  Design\t東京  ",
        "kind":"variant_chat","status":"idle","archived":false})
}

fn reply(cmd: &Value, rows: Value) -> Value {
    json!({"type":"peers:result","chat_id":"a","request_id":cmd["request_id"],"operation":"list",
        "ok":true,"result":{"items":rows,"has_more":false}})
}

fn choose(d: &mut Deck) -> bool {
    let now = Instant::now();
    let (mut page, cmd) = Directory::open(d, now).unwrap();
    page.receive(d, &reply(&cmd, json!([peer("b")])), now);
    d.add_mention(page.rows.remove(0), page.epoch)
}

#[test]
fn peer_reads_are_explicit_correlated_and_scoped_to_the_viewer() {
    let now = Instant::now();
    let d = ready();
    let (mut directory, cmd) = Directory::open(&d, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"peers:list","chat_id":"a","query":"","limit":20,"offset":0,"request_id":cmd["request_id"]})
    );
    let mut other = reply(&cmd, json!([peer("b")]));
    other["request_id"] = json!("stray");
    directory.receive(&d, &other, now);
    assert!(directory.rows.is_empty() && directory.loading());
    let mut archived = peer("old");
    archived["archived"] = true.into();
    let mut hidden = peer("bad");
    hidden["display_name"] = json!("misleading\u{200b}name");
    directory.receive(
        &d,
        &reply(&cmd, json!([peer("a"), archived, hidden, peer("b")])),
        now,
    );
    assert_eq!(directory.rows.len(), 1);
    assert_eq!(directory.rows[0].label, "@Design 東京");
    directory.search = " filter ".into();
    directory.search_changed();
    assert!(directory.rows.is_empty());
    let next = directory.request(false, now).unwrap();
    assert_eq!(next["query"], "filter");
    assert_ne!(next["request_id"], cmd["request_id"]);
    let mut rows = reply(
        &next,
        Value::Array((0..20).map(|i| peer(&i.to_string())).collect()),
    );
    rows["result"]["has_more"] = true.into();
    rows["result"]["next_offset"] = 20.into();
    directory.receive(&d, &rows, now);
    let page = directory.request(true, now).unwrap();
    assert_eq!(page["offset"], 20);
    assert_eq!(page["query"], "filter");
    directory.receive(&d, &reply(&page, json!([peer("b")])), now + WAIT);
    assert!(directory.rows.is_empty() && !directory.loading());
}

#[test]
fn invalid_pages_never_offer_a_peer_or_reissue_a_read() {
    let now = Instant::now();
    let mut d = ready();
    for key in [
        "session_id",
        "operation",
        "chat_id",
        "ok",
        "error",
        "duplicate",
        "failed",
        "changed",
    ] {
        let (mut directory, cmd) = Directory::open(&d, now).unwrap();
        let mut v = reply(&cmd, json!([peer("b")]));
        match key {
            "duplicate" => v["result"]["items"] = json!([peer("b"), peer("b")]),
            "failed" => directory.failed(&cmd),
            "changed" => directory.receive(&d, &json!({"type":"peer:changed","chat_id":"a"}), now),
            _ => v[key] = json!("mismatch"),
        }
        directory.receive(&d, &v, now);
        assert!(directory.rows.is_empty() && !directory.loading(), "{key}");
    }
    let (mut directory, cmd) = Directory::open(&d, now).unwrap();
    d.navigate(Some("b"));
    directory.receive(&d, &reply(&cmd, json!([peer("b")])), now);
    assert!(!directory.current(&d) && directory.rows.is_empty());
}

#[test]
fn only_an_idle_regular_main_accepts_the_literal_session_flag() {
    let now = Instant::now();
    for case in ["native", "main", "flag", "inline", "current"] {
        let mut d = ready();
        let mut s = session("a");
        match case {
            "native" => d.recovery.native = false,
            "main" => d.mention_owner = false,
            "flag" => s["draft_mentions"] = json!(1),
            "inline" => s["inline_attachments"] = false.into(),
            _ => d.active = "b".into(),
        }
        d.ingest(s);
        assert!(Directory::open(&d, now).is_none(), "{case}");
    }
}

#[test]
fn a_mention_only_draft_protects_the_chat_from_deletion() {
    let mut d = ready();
    d.bind_origin("desktop");
    let reads = d.ingest(session("a"));
    let request = reads
        .iter()
        .find(|v| v["type"] == "chat:execution:get")
        .unwrap();
    d.ingest(
        json!({"type":"chat:execution","session_id":"a","request_id":request["request_id"],
        "queue":{"schema":"variant1.input-queue.v1","session_id":"a","revision":0,"items":[]}}),
    );
    d.library.edit = Some(crate::library::Edit::new(
        d.sessions.iter().find(|s| s.id == "a").unwrap(),
    ));
    assert!(d.can_review_delete());
    d.library.edit = None;
    assert!(choose(&mut d));
    d.library.edit = Some(crate::library::Edit::new(
        d.sessions.iter().find(|s| s.id == "a").unwrap(),
    ));
    assert!(!d.can_review_delete());
    d.chats.get_mut("a").unwrap().mentions.remove(0);
    assert!(d.can_review_delete());
}

#[test]
fn mention_only_and_file_mixtures_are_scoped_to_one_submission() {
    for mixed in [false, true] {
        let mut d = ready();
        assert!(choose(&mut d));
        assert!(!choose(&mut d));
        let text = if mixed { "Compare" } else { "" };
        let chat = d.chats.get_mut("a").unwrap();
        chat.draft = text.into();
        if mixed {
            chat.files
                .add(vec![File::from_bytes("test.txt", b"one".to_vec()).unwrap()])
                .unwrap();
        }
        let cmd = d.submit().unwrap();
        assert_eq!(cmd["type"], "chat");
        assert_eq!(cmd["text"], text);
        assert_eq!(
            cmd["references"],
            json!([{"kind":"peer_mention","peer_id":"chat:b","display_name":"Design 東京","owner_chat_id":"a"}])
        );
        assert_eq!(cmd["attachments"][0]["inline_only"] == true, mixed);
        assert!(!d.can_mention() && d.submit().is_none());
        let shown = if mixed {
            "Compare\n\n@Design 東京 (chat:b)"
        } else {
            "@Design 東京 (chat:b)"
        };
        assert_eq!(d.chats["a"].pending.as_ref().unwrap().display_text(), shown);
        d.ingest(json!({"type":"start","session_id":"a","ticket_id":cmd["ticket_id"],"run_id":"r","admission_id":"m"}));
        d.ingest(json!({"type":"done","session_id":"a","ticket_id":cmd["ticket_id"],"run_id":"r","admission_id":"m","text":"ack"}));
        assert_eq!(d.chats["a"].lines[0].text, shown);
        d.chats.get_mut("a").unwrap().draft = "new".into();
        assert!(d.submit().unwrap().get("references").is_none());
    }
}

#[test]
fn stale_or_unconfirmed_mentions_cannot_be_forgotten_or_resent() {
    for lost in [true, false] {
        let mut d = ready();
        assert!(choose(&mut d));
        d.chats.get_mut("a").unwrap().draft = "Unsaved".into();
        let cmd = d.submit().unwrap();
        let mut rejected = json!({"type":"chat:rejected","session_id":"a","ticket_id":"other",
            "error":"draft_mention_changed","text":"untrusted error"});
        d.ingest(rejected.clone());
        assert!(d.current().unwrap().pending.is_some());
        if lost {
            d.failed_send(&cmd);
        } else {
            rejected["ticket_id"] = cmd["ticket_id"].clone();
            let follow = d.ingest(rejected);
            assert!(!follow.iter().any(|v| v["type"] == "chat"));
        }
        let chat = d.current().unwrap();
        assert_eq!(chat.draft, "Unsaved");
        assert!(chat.mentions.stale() && !chat.has_input() && !chat.notice.contains("untrusted"));
        assert!(!d.can_mention() && d.submit().is_none());
        d.chats.get_mut("a").unwrap().mentions.remove(0);
        assert!(choose(&mut d));
        assert_ne!(d.submit().unwrap()["ticket_id"], cmd["ticket_id"]);
    }
}

#[test]
fn commands_reconnects_and_foreign_owners_do_not_consume_a_reference() {
    let mut d = ready();
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let reference = Reference::peer("a", &format!("other:{name}"), name).unwrap();
        assert!(!d.add_mention(reference.clone(), 4));
        assert!(d.add_mention(reference, 1));
    }
    assert!(!d.can_mention());
    assert!(!d.add_mention(Reference::peer("a", "other:9", "nine").unwrap(), 1));
    for command in ["/system-status", " /REMEMBER personal"] {
        d.chats.get_mut("a").unwrap().draft = command.into();
        assert!(d.submit().is_none());
    }
    assert_eq!(d.chats["a"].mentions.items.len(), 8);
    d.offline();
    d.online(2);
    d.mention_owner = true;
    d.ingest(session("a"));
    d.chats.get_mut("a").unwrap().draft = "draft".into();
    assert!(d.submit().is_none() && d.chats["a"].mentions.stale());
    for _ in 0..8 {
        d.chats.get_mut("a").unwrap().mentions.remove(0);
    }
    assert!(!d.add_mention(Reference::peer("b", "other:9", "nine").unwrap(), 2));
    assert!(d.submit().unwrap().get("references").is_none());
}
