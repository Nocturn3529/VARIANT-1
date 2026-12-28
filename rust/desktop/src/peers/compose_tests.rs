use super::*;

fn directory(now: Instant, trial: bool) -> (Deck, Box<Panel>) {
    let deck = session();
    let (mut panel, read) = Panel::open(&deck, now, trial).unwrap();
    panel.receive(&deck, &reply(&read, inbox()), now);
    let cmd = panel
        .act(&deck, Action::Show(Query::directory("")), now)
        .unwrap();
    let list = json!({"items":[
        {"kind":"variant_chat","peer_id":"chat:a","chat_id":"a","status":"idle","display_name":"Owner"},
        {"kind":"external_harness","peer_id":"grok:demo","status":"connected","display_name":"Remote"},
        {"kind":"variant_chat","peer_id":"chat:b","chat_id":"b","status":"busy","display_name":"Peer"},
        {"kind":"variant_chat","peer_id":"chat:c","chat_id":"c","status":"idle","display_name":"Past","archived":true}
    ],"has_more":false});
    panel.receive(&deck, &reply(&cmd, list), now);
    (deck, panel)
}

fn submitted(now: Instant, response: bool) -> (Deck, Box<Panel>, Value, Value) {
    let (deck, mut p) = if response {
        let deck = session();
        let (mut p, read) = Panel::open(&deck, now, false).unwrap();
        let mut first = inbox();
        first["cursor"] = 6.into();
        first["messages"] = json!([message(6)]);
        p.receive(&deck, &reply(&read, first), now);
        p.act(&deck, Action::ReplyTo(0), now);
        (deck, p)
    } else {
        let (deck, mut p) = directory(now, false);
        p.act(&deck, Action::Compose(2), now);
        (deck, p)
    };
    let draft = p.composer.as_mut().unwrap();
    assert_eq!(draft.to, "chat:b");
    let (text, kind) = draft.editor().unwrap();
    assert_eq!(kind.wire(), if response { "result" } else { "notice" });
    *text = "  @chat:a  fixture \n Δ  ".into();
    assert!(p.editing_message());
    assert!(p.act(&deck, Action::SendMessage, now).is_none());
    assert!(p.act(&deck, Action::ReviewMessage, now).is_none());
    assert!(p.composer.as_mut().unwrap().editor().is_none());
    let cmd = p.act(&deck, Action::SendMessage, now).unwrap();
    assert!(p.saving() && p.waiting() && !p.editing_message());
    assert!(p.act(&deck, Action::SendMessage, now).is_none());
    assert!(p.act(&deck, Action::Cancel, now).is_none());
    let request = cmd["request_id"].as_str().unwrap();
    let mut expected = json!({"chat_id":"a","request_id":request,"delivery":"follow_up","text":"@chat:a  fixture \n Δ"});
    if response {
        expected["type"] = "peers:reply".into();
        expected["message_kind"] = "result".into();
        expected["message_id"] = "m6".into();
    } else {
        expected["type"] = "peers:send".into();
        expected["message_kind"] = "notice".into();
        expected["peer_id"] = "chat:b".into();
    }
    assert_eq!(cmd, expected);
    let hash = crate::review::sha256(format!("chat:a\0{request}").as_bytes());
    let receipt = json!({"sender_peer_id":"chat:a","target_peer_id":"chat:b","request_id":request,
        "message_id":format!("peer_message_{}", &hash[..32]), "in_reply_to":if response {"m6"} else {""},
        "message_kind":cmd["message_kind"], "delivery":"follow_up","content":cmd["text"],
        "sequence":7,"state":"queued","evidence":{"sender_kind":"variant_chat"}});
    (deck, p, cmd, receipt)
}

#[test]
fn send_and_reply_store_only_the_reviewed_message_and_do_not_replay() {
    let now = Instant::now();
    for response in [false, true] {
        let (deck, mut p, cmd, receipt) = submitted(now, response);
        assert!(
            p.receive(&deck, &reply(&cmd, receipt.clone()), now)
                .is_none()
        );
        assert!(!p.saving() && !p.waiting());
        assert!(matches!(
            p.composer.as_ref().unwrap().stage,
            Stage::Stored {
                sequence: 7,
                replied: false
            }
        ));
        assert!(p.act(&deck, Action::SendMessage, now).is_none());
        p.act(&deck, Action::Cancel, now);
        let sent = p
            .act(&deck, Action::Show(Query::Sent { before: 0 }), now)
            .unwrap();
        assert_eq!(
            sent,
            json!({"type":"peers:inbox","chat_id":"a","request_id":sent["request_id"],
            "direction":"outgoing","newest":true,"limit":20,"before":0})
        );
        let body = json!({"peer_id":"chat:a","direction":"outgoing","cursor":7,"messages":[receipt],"has_more":false});
        p.receive(&deck, &reply(&sent, body), now);
        assert!(
            matches!(&p.data, Some(Data::Messages(rows)) if rows[0].sent && rows[0].peer == "chat:b"
                && rows[0].request.as_deref() == cmd["request_id"].as_str())
        );
        p.act(&deck, Action::ReplyTo(0), now);
        assert!(p.composer.is_none());
        assert!(
            p.act(&deck, Action::Show(Query::history("chat:b")), now)
                .is_some()
        );
    }
}

#[test]
fn timed_out_send_only_inspects_original_id_and_checks_target_text_kind_and_origin() {
    let now = Instant::now();
    for key in [
        "request_id",
        "sender_peer_id",
        "target_peer_id",
        "content",
        "message_kind",
        "delivery",
        "message_id",
        "in_reply_to",
        "evidence",
    ] {
        let (deck, mut p, cmd, mut receipt) = submitted(now, true);
        let late = now + Duration::from_secs(16);
        p.tick(&deck, late);
        assert!(!p.saving() && matches!(p.composer.as_ref().unwrap().stage, Stage::Unconfirmed));
        assert!(p.act(&deck, Action::SendMessage, late).is_none());
        let lookup = p.act(&deck, Action::InspectReceipt, late).unwrap();
        assert_eq!(
            lookup,
            json!({"type":"peers:inspect","chat_id":"a","request_id":lookup["request_id"],
            "lookup_request_id":cmd["request_id"]})
        );
        assert_ne!(lookup["request_id"], cmd["request_id"]);
        assert!(!p.saving() && p.waiting());
        assert!(p.act(&deck, Action::InspectReceipt, late).is_none());
        p.receive(&deck, &reply(&cmd, receipt.clone()), late);
        assert!(p.waiting());
        let mut wrong = receipt.clone();
        wrong[key] = "mismatch".into();
        p.receive(&deck, &reply(&lookup, wrong), late);
        assert!(
            matches!(p.composer.as_ref().unwrap().stage, Stage::Unconfirmed),
            "{key}"
        );
        let retry = p.act(&deck, Action::InspectReceipt, late).unwrap();
        receipt["state"] = "replied".into();
        p.receive(&deck, &reply(&retry, receipt), late);
        assert!(matches!(
            p.composer.as_ref().unwrap().stage,
            Stage::Stored {
                sequence: 7,
                replied: true
            }
        ));
    }
}

#[test]
fn unconfirmed_delivery_reopens_only_in_original_chat_and_never_replays() {
    for response in [false, true] {
        let now = Instant::now();
        let (mut deck, mut p, send, receipt) = submitted(now, response);
        let shared = p.lookups.clone();
        let request = send["request_id"].as_str().unwrap().to_owned();
        let next = now + Duration::from_secs(16);
        if !response {
            p.tick(&deck, next);
            p.act(&deck, Action::Cancel, next);
            assert!(p.composer.is_none());
            assert!(p.act(&deck, Action::Compose(2), next).is_none());
            assert_eq!(p.composer.as_ref().unwrap().request(), request);
        }
        deck.online(7);
        p.tick(&deck, next);
        assert!(p.composer.is_none());
        drop(p);
        let (mut other, mut panel) = first_page(next);
        other.active = "other".into();
        other.ingest(json!({"type":"chat:session","session":{"id":"other","messages":[]}}));
        panel.chat = other.active.clone();
        panel.lookups = shared.clone();
        assert!(panel.unconfirmed().is_empty());
        assert!(
            panel
                .act(&other, Action::ReopenLookup(request.clone()), next)
                .is_none()
        );
        assert!(panel.composer.is_none());
        let (mut active, mut reopened) = first_page(next);
        active.online(8);
        active.active = "a".into();
        active.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
        reopened.epoch = active.epoch;
        reopened.lookups = shared;
        assert_eq!(
            reopened.unconfirmed(),
            vec![(request.clone(), "chat:b".into())]
        );
        assert!(
            reopened
                .act(&active, Action::ReopenLookup(request.clone()), next)
                .is_none()
        );
        assert_eq!(reopened.composer.as_ref().unwrap().preview().0, "");
        assert!(reopened.act(&active, Action::SendMessage, next).is_none());
        let inspect = reopened.act(&active, Action::InspectReceipt, next).unwrap();
        assert_eq!(inspect["type"], "peers:inspect");
        assert_eq!(inspect["lookup_request_id"], request);
        assert_ne!(inspect["request_id"], request);
        let mut wrong = receipt.clone();
        wrong["content"] = "other text".into();
        reopened.receive(&active, &reply(&inspect, wrong), next);
        assert_eq!(reopened.unconfirmed().len(), 1);
        let check = reopened.act(&active, Action::InspectReceipt, next).unwrap();
        reopened.receive(&active, &reply(&check, receipt), next);
        assert!(reopened.unconfirmed().is_empty());
        assert!(matches!(
            reopened.composer.unwrap().stage,
            Stage::Stored { .. }
        ));
    }
}

#[test]
fn forgetting_a_lookup_is_local_and_does_not_resend_or_grant_a_review() {
    let now = Instant::now();
    let (deck, mut p, _, _) = submitted(now, false);
    assert!(p.act(&deck, Action::ForgetLookup, now).is_none());
    assert_eq!(p.unconfirmed().len(), 1);
    let late = now + Duration::from_secs(16);
    assert!(p.act(&deck, Action::ForgetLookup, late).is_none());
    assert!(p.unconfirmed().is_empty());
    assert!(p.composer.is_none());
    assert!(p.act(&deck, Action::Compose(2), late).is_none());
    assert!(p.act(&deck, Action::SendMessage, late).is_none());
    assert!(p.composer.as_mut().unwrap().editor().is_some());
}

#[test]
fn restrict_recipient_and_reject_stale_review_or_ambiguous_payload() {
    let now = Instant::now();
    let (trial, mut p) = directory(now, true);
    p.act(&trial, Action::Compose(2), now);
    assert!(p.composer.is_none());
    let (mut deck, mut p) = directory(now, false);
    for index in [0, 1, 3, 4] {
        p.act(&deck, Action::Compose(index), now);
        assert!(p.composer.is_none());
    }
    p.act(&deck, Action::Compose(2), now);
    for bad in [
        " ".to_owned(),
        "control\u{202e}".to_owned(),
        "a".repeat(LIMIT + 1),
    ] {
        *p.composer.as_mut().unwrap().editor().unwrap().0 = bad;
        p.act(&deck, Action::ReviewMessage, now);
        assert!(p.act(&deck, Action::SendMessage, now).is_none());
    }
    *p.composer.as_mut().unwrap().editor().unwrap().0 = "abc".into();
    p.act(&deck, Action::ReviewMessage, now);
    assert!(p.act(&deck, Action::SendMessage, now + REVIEW).is_none());
    p.act(&deck, Action::ReviewMessage, now + REVIEW);
    deck.online(6);
    assert!(p.act(&deck, Action::SendMessage, now + REVIEW).is_none());
    assert!(p.composer.is_none());
}

#[test]
fn sent_page_uses_outbound_cursor_and_rejects_incoming_or_unrelated_rows() {
    let query = Query::Sent { before: 0 };
    let mut messages: Vec<_> = (2..=21).rev().map(message).collect();
    for row in &mut messages {
        row["sender_peer_id"] = "chat:a".into();
        row["target_peer_id"] = "chat:b".into();
    }
    let mut sent = json!({"peer_id":"chat:a","cursor":21,"messages":messages,"direction":"outgoing",
        "has_more":true,"next_before":2});
    let (_, next) = Data::read("a", &query, &sent).unwrap();
    assert!(matches!(next, Some(Query::Sent { before: 2 })));
    assert!(Data::read("a", &Query::inbox(), &sent).is_none());
    sent["messages"][0] = message(21);
    assert!(Data::read("a", &query, &sent).is_none());
    sent["messages"][0]["target_peer_id"] = "chat:c".into();
    assert!(Data::read("a", &query, &sent).is_none());
}
