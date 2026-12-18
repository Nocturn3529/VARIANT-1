use super::*;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

fn row() -> Value {
    json!({"tab_id":format!("url:{}","a".repeat(48)),"owner_chat_id":"chat","origin":"https://example.test","document_epoch":9,"proof":"b".repeat(48)})
}
fn scoped(mut message: Value, bound: bool) -> Value {
    if bound {
        message["schema"] = "variant1.managed-preview.v1".into();
        message["revision"] = 45.into();
    }
    message
}

fn opening(now: Instant, bound: bool) -> (Box<Session>, Value) {
    let (session, get) = Session::open("chat", 6, now, bound.then_some(45));
    assert_eq!(
        get,
        scoped(
            json!({"type":"browser:managed:tabs:get","chat_id":"chat","request_id":session.request}),
            bound
        )
    );
    let listing = json!({"type":"browser:managed:tabs","request_id":get["request_id"],"chat_id":"chat","ok":true,
        "expires_in_ms":30000,"revision":45,"tabs":[row()]});
    (session, scoped(listing, bound))
}

fn listed(now: Instant, bound: bool) -> Box<Session> {
    let (mut session, listing) = opening(now, bound);
    assert!(
        session
            .receive(&listing, &Context::default(), &Files::default(), now)
            .unwrap()
            .is_none()
    );
    session
}

fn capturing(now: Instant, bound: bool) -> (Box<Session>, Value) {
    let mut session = listed(now, bound);
    let capture = session.command(now, Choice::Capture(0)).unwrap();
    assert_eq!(
        capture,
        scoped(
            json!({"type":"browser:managed:capture","chat_id":"chat","request_id":session.request,
        "revision":45,"tab_id":row()["tab_id"],"origin":"https://example.test","document_epoch":9,"proof":row()["proof"]}),
            bound
        )
    );
    assert!(session.command(now, Choice::Capture(0)).is_err());
    let mut png = vec![];
    PngEncoder::new(&mut png)
        .write_image(&[91; 18], 3, 2, ExtendedColorType::Rgb8)
        .unwrap();
    let reply = json!({"type":"browser:managed:captured","chat_id":"chat","request_id":session.request,"ok":true,
        "revision":45,"tab_id":row()["tab_id"],"origin":"https://example.test","document_epoch":9,"proof":"c".repeat(48),
        "expires_in_ms":30000,"image_sha256":sha256(&png),
        "media_type":"image/png","image_width":3,"image_height":2,"data_b64":STANDARD.encode(&png)});
    (session, scoped(reply, bound))
}

fn confirming(now: Instant, bound: bool) -> (Box<Session>, Value) {
    let (mut session, mut reply) = capturing(now, bound);
    let ctx = Context::default();
    let files = Files::default();
    let digest = reply["image_sha256"].clone();
    assert!(
        session
            .receive(&reply, &ctx, &files, now)
            .unwrap()
            .is_none()
    );
    erase(&mut reply);
    assert!(reply["proof"] == "" && reply["data_b64"] == "" && reply["image_sha256"] == "");
    let Step::Preview(_, _, stage) = &mut session.step else {
        panic!()
    };
    for _ in 0..500 {
        stage.poll(&ctx, &files).unwrap();
        if matches!(stage, Stage::Ready { .. }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(files.is_empty());
    let confirm = session.command(now, Choice::Add).unwrap();
    assert_eq!(
        confirm,
        scoped(
            json!({"type":"browser:managed:confirm","chat_id":"chat","request_id":session.request,"revision":45,
        "tab_id":row()["tab_id"],"origin":"https://example.test","document_epoch":9,"proof":"c".repeat(48),"image_sha256":digest}),
            bound
        )
    );
    assert_ne!(confirm["request_id"], reply["request_id"]);
    let ack = json!({"type":"browser:managed:confirmed","chat_id":"chat","request_id":session.request,
        "revision":45,"tab_id":row()["tab_id"],"origin":"https://example.test","document_epoch":9,"image_sha256":digest,"ok":true});
    (session, scoped(ack, bound))
}

#[test]
fn bound_selection_schema_and_revision_are_required_at_every_step() {
    let now = Instant::now();
    let ctx = Context::default();
    let files = Files::default();
    for stage in [opening, capturing, confirming] {
        for (key, value) in [
            ("schema", None),
            ("schema", Some(json!("variant1.managed-preview.v2"))),
            ("revision", Some(json!(46))),
            ("origin", Some(json!("https://changed.test"))),
        ] {
            let (mut session, mut reply) = stage(now, true);
            if let Some(v) = value {
                reply[key] = v;
            } else {
                reply.as_object_mut().unwrap().remove(key);
            }
            assert!(session.receive(&reply, &ctx, &files, now).is_err());
            assert!(session.outgoing().is_none());
        }
        let (mut session, reply) = stage(now, false);
        assert!(
            session
                .receive(&scoped(reply, true), &ctx, &files, now)
                .is_err()
        );
    }
    assert!(files.is_empty());
}

#[test]
fn managed_only_returns_an_image_once_after_the_exact_second_approval() {
    let now = Instant::now();
    for bound in [true, false] {
        let (mut session, ack) = confirming(now, bound);
        let files = Files::default();
        let ctx = Context::default();
        let file = session.receive(&ack, &ctx, &files, now).unwrap().unwrap();
        assert!(file.chip.image);
        assert_eq!(file.chip.name, "Tab image 1.png");
        assert!(session.receive(&ack, &ctx, &files, now).is_err());
        assert!(session.command(now, Choice::Add).is_err());
    }
}

#[test]
fn managed_inventory_accepts_only_owned_canonical_origins_and_unique_authority() {
    let mut popup = row();
    popup["tab_id"] = json!(format!("popup:{}", "f".repeat(32)));
    popup["origin"] = json!("http://[::1]:8010");
    assert!(Tab::read(&popup, "chat").is_ok());
    for origin in [
        "http://a.test:80",
        "https://a.test:443",
        "https://a.test/",
        "https://A.test",
        "https://a.test?token=1",
        "https://a.test#p",
        "https://user:password@a.test",
        "file:///tmp",
        "about:blank",
        "https://a.test/path",
    ] {
        let mut r = row();
        r["origin"] = json!(origin);
        assert!(Tab::read(&r, "chat").is_err());
    }
    for (key, value) in [
        ("owner_chat_id", json!("foreign")),
        ("tab_id", json!("url:x")),
        ("proof", json!("C".repeat(48))),
        ("document_epoch", json!(0)),
        ("document_epoch", json!((1u64 << 52) + 1)),
        ("path", json!("secret")),
    ] {
        let mut r = row();
        r[key] = value;
        assert!(Tab::read(&r, "chat").is_err());
    }
    for tabs in [vec![row(), row()], vec![row(), popup]] {
        let now = Instant::now();
        let (mut session, get) = Session::open("chat", 1, now, None);
        let mut reply = json!({"type":"browser:managed:tabs","request_id":get["request_id"],"chat_id":"chat","ok":true,
            "expires_in_ms":30000,"revision":45,"tabs":tabs});
        assert!(
            session
                .receive(&reply, &Context::default(), &Files::default(), now)
                .is_err()
        );
        erase(&mut reply);
        assert!(reply["tabs"][0]["proof"] == "" && reply["tabs"][1]["proof"] == "");
    }
}

#[test]
fn managed_mismatched_or_malformed_images_cannot_reach_review() {
    let now = Instant::now();
    for (key, value) in [
        ("proof", row()["proof"].clone()),
        ("request_id", json!("wrong")),
        ("image_sha256", json!("0".repeat(64))),
        ("image_width", json!(3841)),
        ("image_height", json!(0)),
        ("data_b64", json!("broken")),
        ("ok", json!(false)),
        ("media_type", json!("image/jpeg")),
        ("origin", json!("https://other.test")),
        ("document_epoch", json!(8)),
        ("revision", json!(46)),
        ("chat_id", json!("other")),
        ("expires_in_ms", json!(31000)),
    ] {
        let (mut session, mut reply) = capturing(now, false);
        reply[key] = value;
        assert!(
            session
                .receive(&reply, &Context::default(), &Files::default(), now)
                .is_err()
        );
    }
    assert!(
        listed(now, false)
            .command(now + TTL, Choice::Capture(0))
            .is_err()
    );
}

#[test]
fn managed_stale_or_changed_confirmation_never_returns_the_draft_file() {
    let now = Instant::now();
    let ctx = Context::default();
    let files = Files::default();
    for (key, value) in [
        ("image_sha256", json!("a".repeat(64))),
        ("ok", json!(false)),
        ("chat_id", json!("other")),
        ("tab_id", json!("url:foreign")),
        ("origin", json!("https://other.test")),
        ("document_epoch", json!(10)),
        ("revision", json!(7)),
        ("data_b64", json!("not expected")),
    ] {
        let (mut session, mut ack) = confirming(now, false);
        ack[key] = value;
        assert!(session.receive(&ack, &ctx, &files, now).is_err());
    }
    let (mut session, ack) = confirming(now, false);
    assert!(session.receive(&ack, &ctx, &files, now + TTL).is_err());
}

#[test]
fn managed_rejects_a_decoded_size_that_differs_from_the_claim() {
    let now = Instant::now();
    let (mut session, mut reply) = capturing(now, false);
    reply["image_width"] = json!(4);
    let ctx = Context::default();
    let files = Files::default();
    assert!(
        session
            .receive(&reply, &ctx, &files, now)
            .unwrap()
            .is_none()
    );
    let Step::Preview(_, _, Stage::Preparing(rx)) = &session.step else {
        panic!()
    };
    assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_none());
    assert!(session.command(now, Choice::Add).is_err());
}
