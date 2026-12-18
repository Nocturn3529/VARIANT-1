use super::*;
use crate::deck::{Chat, PendingTurn, Summary};
use preview::sha256;

pub(super) fn active() -> Deck {
    let mut deck = Deck::default();
    deck.online(10);
    deck.active = "chat-a".into();
    deck.sessions.push(Summary {
        id: deck.active.clone(),
        title: "Notes".into(),
        ..Default::default()
    });
    let chat = deck
        .chats
        .entry(deck.active.clone())
        .or_insert_with(Chat::default);
    chat.loaded = true;
    chat.pending = Some(PendingTurn {
        run: "run-a".into(),
        admission: "admit-a".into(),
        ..Default::default()
    });
    deck
}

fn online(deck: &mut Deck) -> Reviews {
    let mut reviews = Reviews::default();
    let register = reviews.register(deck);
    assert_eq!(register["type"], "patch:review:register");
    reviews.receive(
        deck,
        json!({"type":"patch:review:registered","request_id":register["request_id"],"ok":true}),
        Instant::now(),
    );
    reviews
}

pub(super) fn seal(msg: &mut Value) {
    let p = &mut msg["preview"];
    p.as_object_mut().unwrap().remove("preview_digest");
    p.sort_all_objects();
    p["preview_digest"] = sha256(&serde_json::to_vec(p).unwrap()).into();
}

fn frame() -> Value {
    let root = if cfg!(windows) {
        r"C:\Review"
    } else {
        "/Review"
    };
    let path = std::path::Path::new(root).join("first.txt");
    let marker = std::path::Path::new(root).join("empty");
    let (old, new) = ("before\r\n\t東京\nsecret", "after\n\t東京\nsecret");
    let diff = format!(
        "--- {0}\n+++ {0}\n@@ -1,3 +1,3 @@\n-before\r\n+after\n \t東京\n secret\n\\ No newline at end of file\n",
        path.display()
    );
    let empty = format!("--- /dev/null\n+++ {}\n", marker.display());
    let mut msg = json!({
    "type":"patch:review:request","request_id":"proposal","chat_id":"chat-a",
    "run_id":"run-a","admission_id":"admit-a","remaining_ms":120000,
    "preview":{"schema":"variant1.patch-review.v1","complete":true,
        "approval_id":"patch_trial","operation_id":format!("capop_{}", "a".repeat(64)),
        "request_sha256":"b".repeat(64),"chat_id":"chat-a","run_id":"run-a",
        "kernel_generation":3,"workspace_revision":2,"cwd":root,
        "workspace_root_ids":[root],"origin":{"chat_id":"chat-a","run_id":"run-a","kernel_generation":"3"},
        "scope":{"chat_id":"chat-a","workspace_revision":2,"kernel_generation":3},
        "files":[
            {"path":path,"action":"replace","operations":["replace","replace"],
            "base":{"exists":true,"bytes":old.len(),"sha256":sha256(old.as_bytes()),"device":"1","inode":"1","mtime_ns":"1","mode":420},
            "result":{"exists":true,"bytes":new.len(),"sha256":sha256(new.as_bytes())},"diff":diff},
            {"path":marker,"action":"create","operations":["create"],
            "base":{"exists":false,"bytes":0,"sha256":"","device":"0","inode":"0","mtime_ns":"0","mode":0},
            "result":{"exists":true,"bytes":0,"sha256":sha256(&[])},"diff":empty}
        ]}});
    seal(&mut msg);
    msg
}

pub(crate) fn pending() -> (Deck, Reviews) {
    let mut deck = active();
    let mut reviews = online(&mut deck);
    assert!(
        reviews
            .receive(&mut deck, frame(), Instant::now())
            .is_none()
    );
    assert!(reviews.pending.is_some());
    (deck, reviews)
}

fn read_all(reviews: &mut Reviews) {
    let r = reviews.pending.as_mut().unwrap();
    for i in 0..r.preview.files.len() {
        r.index = i;
        r.mark_viewed();
    }
    assert!(r.ready());
}

#[test]
fn review_preserves_full_unsigned_file_identity() {
    for (inode, accepted) in [
        (u128::MAX.to_string(), true),
        (format!("{}0", u128::MAX), false),
        ("-1".to_owned(), false),
    ] {
        let mut proposal = frame();
        proposal["preview"]["files"][0]["base"]["inode"] = inode.into();
        seal(&mut proposal);
        let mut deck = active();
        let mut reviews = online(&mut deck);
        reviews.receive(&mut deck, proposal, Instant::now());
        assert_eq!(reviews.pending.is_some(), accepted);
    }
}

#[test]
fn all_files_require_an_explicit_single_decision_bound_to_the_digest() {
    let (mut deck, mut reviews) = pending();
    let r = reviews.pending.as_mut().unwrap();
    let f = &r.preview.files[0];
    assert_eq!(f.operations.len(), 2);
    assert!(f.diff.contains("\r\n+after\n \t東京"));
    assert_eq!(r.preview.files[1].after, 0);
    r.mark_viewed();
    assert!(!r.ready());
    read_all(&mut reviews);
    let answer = reviews.decide(&deck, true, Instant::now()).unwrap();
    assert_eq!(
        answer,
        json!({"type":"patch:review:response","request_id":"proposal","chat_id":"chat-a",
        "run_id":"run-a","admission_id":"admit-a","approval_id":"patch_trial",
        "preview_digest":frame()["preview"]["preview_digest"],"approved":true})
    );
    assert!(!answer.to_string().contains("secret"));
    assert!(reviews.decide(&deck, true, Instant::now()).is_none());
    assert!(
        reviews
            .receive(&mut deck, frame(), Instant::now())
            .is_none()
    );
    assert!(reviews.pending.is_none());
    let mut ack =
        json!({"type":"patch:review:ack","request_id":"other","accepted":true,"approved":true});
    reviews.receive(&mut deck, ack.clone(), Instant::now());
    assert!(reviews.waiting());
    ack["request_id"] = "proposal".into();
    reviews.receive(&mut deck, ack, Instant::now());
    assert!(!reviews.waiting());
    assert!(deck.current().unwrap().notice.is_empty());
}

#[test]
fn stale_or_unreviewed_proposals_cannot_be_approved() {
    for cause in [
        "unseen",
        "chat",
        "run",
        "admission",
        "generation",
        "workspace",
        "closing",
        "expired",
        "switching",
    ] {
        let (mut d, mut reviews) = pending();
        let mut now = Instant::now();
        if cause != "unseen" {
            read_all(&mut reviews);
        }
        let c = d.chats.get_mut("chat-a").unwrap();
        match cause {
            "chat" => d.active = "other".into(),
            "run" => c.pending.as_mut().unwrap().run = "other".into(),
            "admission" => c.pending.as_mut().unwrap().admission = "other".into(),
            "closing" => c.pending.as_mut().unwrap().stopping = true,
            "workspace" => d.sessions[0].root = "different".into(),
            "generation" => c.generation = Some(5),
            "expired" => now += Duration::from_secs(121),
            "switching" => {
                d.navigate(None).unwrap();
            }
            _ => {}
        }
        assert_eq!(
            reviews.decide(&d, true, now).unwrap()["approved"],
            false,
            "{cause}"
        );
        assert!(reviews.pending.is_none());
    }
}

#[test]
fn invalid_previews_are_denied_without_requesting_a_decision() {
    for case in [
        "missing",
        "duplicate",
        "control",
        "changed",
        "size",
        "digest",
        "root",
        "identity",
        "timed",
        "partial",
        "unsafe",
        "count",
        "contents",
        "action",
        "outside",
        "hunks",
        "before",
        "foreign",
        "schema",
    ] {
        let mut d = active();
        let mut reviews = online(&mut d);
        let mut msg = frame();
        let p = &mut msg["preview"];
        match case {
            "missing" => {
                p.as_object_mut().unwrap().remove("origin");
            }
            "duplicate" => p["files"][1] = p["files"][0].clone(),
            "control" => {
                p["files"][0]["diff"] = p["files"][0]["diff"]
                    .as_str()
                    .unwrap()
                    .replace("after", "aft\rr")
                    .into()
            }
            "changed" => {
                p["files"][0]["diff"] = p["files"][0]["diff"]
                    .as_str()
                    .unwrap()
                    .replace("after", "other")
                    .into()
            }
            "size" => p["files"][0]["result"]["bytes"] = 200.into(),
            "digest" => p["request_sha256"] = "bad".into(),
            "root" => p["workspace_root_ids"] = json!([]),
            "identity" => p["scope"]["workspace_revision"] = 1.into(),
            "timed" => msg["remaining_ms"] = 0.into(),
            "partial" => p["complete"] = false.into(),
            "unsafe" => p["files"][0]["path"] = "unsafe\u{202e}".into(),
            "count" => p["files"] = json!(vec![p["files"][0].clone(); 51]),
            "contents" => p["origin"]["x"] = "x".repeat(512 * 1024).into(),
            "action" => p["files"][0]["action"] = "delete".into(),
            "outside" => p["files"][0]["path"] = "../x".into(),
            "hunks" => {
                p["files"][0]["diff"] = p["files"][0]["diff"]
                    .as_str()
                    .unwrap()
                    .replace("+1,3", "+1,4")
                    .into()
            }
            "before" => p["files"][0]["base"]["exists"] = false.into(),
            "foreign" => msg["admission_id"] = "other".into(),
            "schema" => p["schema"] = "variant1.patch-review.v0".into(),
            _ => unreachable!(),
        }
        if case != "changed" {
            seal(&mut msg);
        }
        let reply = reviews.receive(&mut d, msg, Instant::now()).unwrap();
        assert_eq!(reply["approved"], false, "{case}");
        assert!(reviews.pending.is_none());
        assert!(!d.current().unwrap().notice.contains("secret"));
    }
}

#[test]
fn explicit_registration_is_per_connection_and_an_old_request_never_reappears() {
    let mut d = active();
    let mut reviews = Reviews::default();
    let register = reviews.register(&mut d);
    let mismatch = json!({"type":"patch:review:registered","request_id":"wrong","ok":true});
    reviews.receive(&mut d, mismatch, Instant::now());
    let mut request = frame();
    let refused = reviews
        .receive(&mut d, request.clone(), Instant::now())
        .unwrap();
    assert_eq!(refused["approved"], false);
    reviews.receive(
        &mut d,
        json!({"type":"patch:review:registered","request_id":register["request_id"],"ok":true}),
        Instant::now(),
    );
    request["request_id"] = "again".into();
    assert_eq!(
        reviews.receive(&mut d, request, Instant::now()).unwrap()["approved"],
        false
    );
    let (mut d, mut reviews) = pending();
    reviews.disconnect(&mut d);
    assert!(reviews.pending.is_none());
    d.online(11);
    let register = reviews.register(&mut d);
    reviews.receive(
        &mut d,
        json!({"type":"patch:review:registered","request_id":register["request_id"],"ok":true}),
        Instant::now(),
    );
    assert!(reviews.receive(&mut d, frame(), Instant::now()).is_none());
    assert!(reviews.pending.is_none());
}

#[test]
fn timeout_host_cancellation_and_unknown_delivery_never_resend_approval() {
    let (mut d, mut reviews) = pending();
    let later = Instant::now() + Duration::from_secs(125);
    assert_eq!(reviews.tick(&mut d, later).unwrap()["approved"], false);
    assert!(reviews.tick(&mut d, later).is_none());
    let (mut d, mut reviews) = pending();
    let mut closed =
        json!({"type":"patch:review:closed","request_id":"proposal","chat_id":"other"});
    reviews.receive(&mut d, closed.clone(), Instant::now());
    assert!(reviews.pending.is_some());
    closed["chat_id"] = "chat-a".into();
    reviews.receive(&mut d, closed, Instant::now());
    assert!(reviews.pending.is_none());
    let (mut d, mut reviews) = pending();
    read_all(&mut reviews);
    assert_eq!(
        reviews.decide(&d, true, Instant::now()).unwrap()["approved"],
        true
    );
    assert!(reviews.tick(&mut d, later).is_none());
    assert!(d.current().unwrap().notice.contains("wasn’t confirmed"));
    assert!(!reviews.waiting());
}

#[test]
fn repeated_delivery_does_not_replace_a_live_review_or_allow_a_changed_request() {
    let (mut deck, mut reviews) = pending();
    let now = Instant::now();
    read_all(&mut reviews);
    assert!(reviews.receive(&mut deck, frame(), now).is_none());
    let mut collision = frame();
    collision["request_id"] = "second".into();
    collision["preview"]["approval_id"] = "patch_second".into();
    seal(&mut collision);
    let refused = reviews.receive(&mut deck, collision, now).unwrap();
    assert_eq!(refused["request_id"], "second");
    assert_eq!(refused["approved"], false);
    assert!(reviews.pending.as_ref().unwrap().ready());
    let mut changed = frame();
    changed["admission_id"] = "admit-b".into();
    let revoked = reviews.receive(&mut deck, changed, now).unwrap();
    assert_eq!(revoked["admission_id"], "admit-a");
    assert_eq!(revoked["approved"], false);
    assert!(reviews.decide(&deck, true, now).is_none());
}

#[test]
fn reconnect_and_send_failure_never_carry_a_decision_to_another_connection() {
    for stage in ["reviewing", "responding", "send failed"] {
        let (mut deck, mut reviews) = pending();
        read_all(&mut reviews);
        let now = Instant::now();
        if stage != "reviewing" {
            let cmd = reviews.decide(&deck, true, now).unwrap();
            if stage == "send failed" {
                assert!(reviews.failed(&mut deck, &cmd));
                assert!(!reviews.waiting());
            }
        }
        deck.online(21);
        reviews.register(&mut deck);
        assert!(reviews.decide(&deck, true, now).is_none());
        assert!(!reviews.waiting());
        if stage != "reviewing" {
            assert!(deck.current().unwrap().notice.contains("wasn’t confirmed"));
        }
    }
}
