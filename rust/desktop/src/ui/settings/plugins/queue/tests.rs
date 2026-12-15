use super::super::super::tests::render;
use super::*;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(7);
    d.active = "current".into();
    d.chats.entry("current".into()).or_default().loaded = true;
    d.plugin_queue = true;
    d
}

fn item() -> Value {
    json!({"job_id":"job_01","action":"install","package_id":"test.1","version":"2.0-dev+extra",
        "activate":true,"digest":"1".repeat(64),"status":"queued"})
}

fn data() -> Value {
    json!({"schema":QUEUE,"review_id":"a".repeat(32),"remaining_ms":120000,"items":[item()],"more":false})
}

fn frame(cmd: &Value, result: Value) -> Value {
    json!({"type":"extension-v2:accepted","schema":"variant1.extension-command.v2",
        "operation":cmd["type"].as_str().unwrap().strip_prefix("extension-v2:").unwrap(),
        "request_id":cmd["request_id"],"chat_id":"current","result":result})
}

fn loaded(now: Instant) -> (Panel, Value) {
    let mut p = Panel::new(&deck()).unwrap();
    assert!(p.inventory.is_none() && p.queue.is_none() && p.pending.is_none());
    assert!(p.refresh(now).is_none() && p.inspect(now).is_none());
    let cmd = p.read_queue(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"extension-v2:review-queued","chat_id":"current","request_id":cmd["request_id"]})
    );
    assert!(p.permits_queue(&cmd, now));
    assert!(p.read_queue(now).is_none());
    p.receive(&frame(&cmd, data()), now);
    assert!(!p.permits_queue(&cmd, now));
    assert!(p.queue.is_some() && p.inventory.is_none());
    (p, cmd)
}

fn cancel(now: Instant) -> (Panel, Value, Value) {
    let (mut p, read) = loaded(now);
    assert!(p.cancel_queued(true, now).is_none());
    p.choose_queued(0, now);
    let cmd = p.cancel_queued(true, now).unwrap();
    assert!(p.permits_queue(&cmd, now));
    assert_ne!(cmd["request_id"], read["request_id"]);
    assert_eq!(
        cmd,
        json!({"type":"extension-v2:cancel-queued","chat_id":"current",
        "request_id":cmd["request_id"],"review_id":"a".repeat(32),"item":item(),"approved":true})
    );
    let result =
        json!({"schema":QUEUE,"review_id":cmd["review_id"],"item":item(),"cancelled":true});
    (p, cmd, result)
}

#[test]
fn only_current_regular_main_can_send_the_exact_one_use_request() {
    let now = Instant::now();
    let (mut p, cmd, result) = cancel(now);
    assert!(p.read_queue(now).is_none() && p.cancel_queued(true, now).is_none());
    let mut altered = cmd.clone();
    altered["item"]["activate"] = false.into();
    assert!(!p.permits_queue(&altered, now));
    assert!(!p.permits_queue(&cmd, now + LIMIT));
    let mut d = deck();
    assert!(p.current(&d));
    d.active = "another".into();
    d.chats.entry("another".into()).or_default().loaded = true;
    assert!(!p.current(&d));
    d.active = "current".into();
    d.online(8);
    assert!(!p.current(&d));
    d.offline();
    assert!(!d.plugin_queue && Panel::new(&d).is_none());
    p.receive(&frame(&cmd, result), now);
    assert!(p.notice.starts_with("Queued request cancelled"));
    assert!(!p.permits_queue(&cmd, now));
    assert!(p.queue.is_none() && p.pending.is_none());
    assert!(p.cancel_queued(true, now).is_none());
}

#[test]
fn rejects_stale_extra_or_cross_chat_receipts_and_never_retries() {
    let now = Instant::now();
    for (pointer, value) in [
        ("/type", json!("extension-v2:rejected")),
        ("/chat_id", json!("other")),
        ("/operation", json!("confirm")),
        ("/schema", json!("unknown")),
        ("/result/cancelled", json!(false)),
        ("/result/review_id", json!("0".repeat(32))),
        ("/result/item/digest", json!("2".repeat(64))),
        ("/result/item/job_id", json!("other")),
    ] {
        let (mut p, cmd, result) = cancel(now);
        let mut reply = frame(&cmd, result.clone());
        *reply.pointer_mut(pointer).unwrap() = value;
        p.receive(&reply, now);
        assert_eq!(p.notice, UNKNOWN);
        assert!(p.queue.is_none() && p.pending.is_none());
        p.receive(&frame(&cmd, result), now);
        assert_eq!(p.notice, UNKNOWN);
        assert!(p.cancel_queued(true, now).is_none());
    }
    let (mut p, cmd, result) = cancel(now);
    let mut reply = frame(&cmd, result);
    reply["request_id"] = "wrong".into();
    p.receive(&reply, now);
    assert!(p.pending.is_some());
    p.expire(now + LIMIT);
    assert!(p.pending.is_none() && p.queue.is_none());
    assert_eq!(p.notice, UNKNOWN);
}

#[test]
fn rows_are_bounded_unique_preserved_in_host_order_and_never_include_source() {
    let now = Instant::now();
    let parse = |value: &Value| Review::parse(value, now, now);
    for (pointer, bad) in [
        ("/review_id", json!("A".repeat(32))),
        ("/remaining_ms", json!(0)),
        ("/remaining_ms", json!(120001)),
        ("/more", json!(0)),
        ("/schema", json!(SCHEMA)),
        ("/items/0/job_id", json!("")),
        ("/items/0/job_id", json!("path/job")),
        ("/items/0/job_id", json!("x".repeat(129))),
        ("/items/0/action", json!("activate")),
        ("/items/0/digest", json!("Z".repeat(64))),
        ("/items/0/digest", json!("a".repeat(63))),
        ("/items/0/package_id", json!("UPPER")),
        ("/items/0/package_id", json!("bad+id")),
        ("/items/0/version", json!("v 2")),
        ("/items/0/activate", json!("false")),
        ("/items/0/status", json!("running")),
        ("/items", json!([item(), item()])),
    ] {
        let mut v = data();
        *v.pointer_mut(pointer).unwrap() = bad;
        assert!(parse(&v).is_none(), "{pointer}");
    }
    let mut v = data();
    v["items"][0]["source"] = json!("private");
    assert!(parse(&v).is_none());
    let mut rows = Vec::new();
    for idx in 0..33 {
        let mut job = item();
        job["job_id"] = json!(format!("job-{}", 33 - idx));
        job["package_id"] = json!("");
        job["version"] = json!("");
        job["action"] = json!(["install", "update", "rollback", "promote_dev_mount"][idx % 4]);
        rows.push(job);
    }
    v["items"] = json!(rows);
    assert!(parse(&v).is_none());
    rows.pop();
    v["items"] = json!(rows);
    v["more"] = true.into();
    let q = parse(&v).unwrap();
    assert_eq!(q.items, rows);
    assert!(q.more);
}

#[test]
fn installed_and_queue_reviews_are_independent_but_supersede_each_other() {
    let now = Instant::now();
    let mut d = deck();
    d.plugin_review = true;
    d.plugin_queue = false;
    let (mut p, cmd) = Panel::open(&d, now).unwrap();
    p.receive(
        &frame(
            &cmd,
            json!({"schema":SCHEMA,"review_id":"b".repeat(32),"remaining_ms":30000,
        "items":[],"source_review":true}),
        ),
        now,
    );
    assert!(p.inventory.is_some() && p.read_queue(now).is_none());
    d.plugin_queue = true;
    let (mut p, cmd) = Panel::open(&d, now).unwrap();
    assert_eq!(cmd["type"], "extension-v2:review");
    assert!(p.failed(&cmd));
    let read = p.read_queue(now).unwrap();
    assert!(p.inventory.is_none() && p.queue.is_none());
    p.receive(&frame(&read, data()), now);
    p.choose_queued(0, now);
    assert!(p.refresh(now).is_some());
    assert!(p.cancel_queued(true, now).is_none());
    let (mut p, _) = loaded(now);
    p.choose_queued(0, now);
    assert!(
        p.cancel_queued(true, now + Duration::from_secs(120))
            .is_none()
    );
    assert!(p.queue.is_none() && p.pending.is_none());
    assert_eq!(p.notice, EXPIRED);
}

#[test]
fn compact_review_has_distinct_local_back_and_explicit_cancel() {
    for width in [280., 580.] {
        for key in ["Back", "Cancel queued request"] {
            let now = Instant::now();
            let ctx = Context::default();
            crate::ui::desktop_style(&ctx);
            let mut p = Panel::new(&deck()).unwrap();
            let show = |p: &mut Panel, hit| {
                render(&ctx, hit, width, |ui| {
                    p.draw(ui, &mut sidebar::Manager::default(), now)
                })
            };
            let (home, none) = show(&mut p, None);
            assert!(none.is_none());
            let request = show(&mut p, Some(home["Review queued requests…"]))
                .1
                .unwrap();
            p.receive(&frame(&request, data()), now);
            let (list, none) = show(&mut p, None);
            assert!(none.is_none() && list.contains_key("Job · job_01"));
            assert!(show(&mut p, Some(list["Review cancellation…"])).1.is_none());
            let (review, none) = show(&mut p, None);
            assert!(none.is_none() && review.contains_key("Package · test.1"));
            assert!(review.contains_key("Queued work record digest"));
            let command = show(&mut p, Some(review[key])).1;
            if key == "Back" {
                assert!(command.is_none() && p.pending.is_none() && p.queue.is_none());
            } else {
                let cmd = command.unwrap();
                assert_eq!(cmd["item"], item());
                assert_eq!(cmd["approved"], true);
            }
            assert!(show(&mut p, None).1.is_none());
        }
    }
}
