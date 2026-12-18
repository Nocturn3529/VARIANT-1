use super::super::Preferences;
use super::*;
use crate::deck::{PendingTurn, Summary};

fn armed() -> Value {
    json!({"chat_id":"a","trace_id":"1".repeat(48),"review_id":"2".repeat(48),
        "run_id":"","admission_id":"","requires_share":true,"state":"armed","bytes":0,
        "sha256":"","remaining_ms":119999})
}

fn setup(now: Instant) -> (Deck, Preferences) {
    let mut d = Deck::default();
    d.online(1);
    d.active = "a".into();
    d.sessions.push(Summary {
        id: "a".into(),
        ..Default::default()
    });
    d.chats.entry("a".into()).or_default().loaded = true;
    let mut p = Preferences::default();
    p.sync(&d, now);
    p.trace = Trace::arm(&d, &armed(), now);
    assert!(p.trace.is_some());
    (d, p)
}

fn turn(d: &mut Deck) {
    d.chats.get_mut("a").unwrap().pending = Some(PendingTurn {
        ticket: "local".into(),
        run: "a".repeat(48),
        admission: "b".repeat(48),
        ..Default::default()
    });
}

fn status(share: bool) -> Value {
    json!({"type":"browser:trace:status","chat_id":"a","trace_id":"1".repeat(48),
        "review_id":if share{"4".repeat(48)}else{"3".repeat(48)},
        "run_id":"a".repeat(48),"admission_id":"b".repeat(48),"requires_share":true,
        "state":if share{"awaiting_share"}else{"recording"},
        "bytes":if share{1004}else{0},"sha256":if share{"c".repeat(64)}else{String::new()},
        "remaining_ms":120000})
}

fn ack(cmd: &Value, accepted: bool) -> Value {
    json!({"type":"browser:trace:ack","request_id":cmd["request_id"],"chat_id":"a",
        "trace_id":cmd["trace_id"],"review_id":cmd["review_id"],"accepted":accepted})
}

#[test]
fn trace_accepts_only_an_exact_armed_receipt_and_never_starts_on_its_own() {
    let now = Instant::now();
    let (mut deck, mut prefs) = setup(now);
    for (key, value) in [
        ("chat_id", json!("b")),
        ("trace_id", json!("A".repeat(48))),
        ("review_id", json!("foo")),
        ("run_id", json!("abc")),
        ("sha256", json!("a".repeat(64))),
        ("requires_share", json!(false)),
        ("remaining_ms", json!(0)),
        ("remaining_ms", json!(120001)),
        ("bytes", json!(1)),
        ("other", json!("")),
    ] {
        let mut data = armed();
        data[key] = value;
        assert!(Trace::arm(&deck, &data, now).is_none(), "{key}");
    }
    assert!(
        prefs
            .trace
            .as_mut()
            .unwrap()
            .decide(&deck, true, now)
            .is_none()
    );
    prefs.trace_event(&deck, &status(false), now);
    assert_eq!(prefs.trace.as_ref().unwrap().phase(), Phase::Armed);
    turn(&mut deck);
    assert!(Trace::arm(&deck, &armed(), now).is_none());
    prefs.trace_event(&deck, &status(true), now);
    assert_eq!(prefs.trace.as_ref().unwrap().phase(), Phase::Armed);
    prefs.trace_event(&deck, &status(false), now);
    assert_eq!(prefs.trace.as_ref().unwrap().phase(), Phase::Recording);
    assert!(
        prefs
            .trace
            .as_mut()
            .unwrap()
            .decide(&deck, true, now)
            .is_none()
    );
}

#[test]
fn trace_exact_archive_only_one_decision_and_strict_ack() {
    let now = Instant::now();
    let (mut d, mut p) = setup(now);
    turn(&mut d);
    p.trace_event(&d, &status(false), now);
    for (key, value) in [
        ("chat_id", json!("b")),
        ("trace_id", json!("5".repeat(48))),
        ("review_id", json!("2".repeat(48))),
        ("review_id", json!("3".repeat(48))),
        ("run_id", json!("5".repeat(48))),
        ("admission_id", json!("5".repeat(48))),
        ("bytes", json!(268435457)),
        ("bytes", json!(0)),
        ("bytes", json!(1.2)),
        ("sha256", json!("C".repeat(64))),
        ("requires_share", json!("true")),
        ("remaining_ms", json!(0)),
        ("remaining_ms", json!(120001)),
        ("path", json!("a")),
    ] {
        let mut msg = status(true);
        msg[key] = value;
        p.trace_event(&d, &msg, now);
        assert_eq!(p.trace.as_ref().unwrap().phase(), Phase::Recording, "{key}");
    }
    p.trace_event(&d, &status(true), now);
    let t = p.trace.as_mut().unwrap();
    assert!(t.sharing());
    let msg = t.decide(&d, true, now).unwrap();
    assert_eq!(
        msg,
        json!({"type":"browser:trace:decision","request_id":msg["request_id"],
        "chat_id":"a","trace_id":"1".repeat(48),"review_id":"4".repeat(48),
        "run_id":"a".repeat(48),"admission_id":"b".repeat(48),"share":true,
        "bytes":1004,"sha256":"c".repeat(64)})
    );
    assert!(t.decide(&d, false, now).is_none());
    for field in ["chat_id", "request_id", "trace_id", "review_id", "accepted"] {
        let mut receipt = ack(&msg, true);
        receipt[field] = json!("other");
        p.trace_event(&d, &receipt, now);
        assert!(p.trace.as_ref().unwrap().sending());
    }
    p.trace_event(&d, &ack(&msg, true), now);
    p.trace_event(&d, &status(true), now);
    assert!(p.trace.is_none());
}

#[test]
fn trace_discard_at_any_stage_never_sends_the_archive_or_retries() {
    let now = Instant::now();
    for stage in 0..3 {
        let (mut d, mut p) = setup(now);
        if stage > 0 {
            turn(&mut d);
            p.trace_event(&d, &status(false), now);
        }
        if stage == 2 {
            p.trace_event(&d, &status(true), now);
        }
        let g = p.trace.as_mut().unwrap();
        let before = g.phase();
        let cmd = g.decide(&d, false, now).unwrap();
        assert_eq!(cmd.as_object().unwrap().len(), 8);
        assert_eq!(cmd["share"], false);
        assert!(cmd.get("bytes").is_none() && cmd.get("sha256").is_none());
        assert_eq!(cmd["run_id"] == "", stage == 0);
        assert_eq!(cmd["admission_id"] == "", stage == 0);
        p.trace_event(&d, &ack(&cmd, false), now);
        assert_eq!(p.trace.as_ref().unwrap().phase(), before);
        assert!(!p.trace.as_ref().unwrap().sending());
        let mut end = cmd.clone();
        end.as_object_mut().unwrap().remove("request_id");
        end.as_object_mut().unwrap().remove("share");
        end["type"] = json!("browser:trace:status");
        end["requires_share"] = json!(true);
        end["state"] = json!("closed");
        end["remaining_ms"] = json!(0);
        end["bytes"] = json!(0);
        end["sha256"] = json!("");
        p.trace_event(&d, &end, now);
        assert!(p.trace.is_none());
    }
}

#[test]
fn trace_pending_discard_cannot_become_approval_when_recording_ends() {
    let now = Instant::now();
    let (mut d, mut p) = setup(now);
    turn(&mut d);
    p.trace_event(&d, &status(false), now);
    let cmd = p.trace.as_mut().unwrap().decide(&d, false, now).unwrap();
    p.trace_event(&d, &status(true), now);
    p.trace_event(&d, &ack(&cmd, false), now);
    let t = p.trace.as_ref().unwrap();
    assert_eq!(t.phase(), Phase::Review);
    assert!(!t.sending());
}

#[test]
fn trace_is_revoked_on_owner_change_settlement_cancel_expiry_or_lost_decision() {
    let now = Instant::now();
    for case in [
        "switch",
        "offline",
        "expiry",
        "cancel",
        "settled",
        "ticket",
        "admission",
        "lost",
        "failed",
        "unreadable",
    ] {
        let (mut d, mut p) = setup(now);
        turn(&mut d);
        p.trace_event(&d, &status(false), now);
        p.trace_event(&d, &status(true), now);
        let c = d.chats.get_mut("a").unwrap();
        let mut after = now;
        match case {
            "switch" => d.active = "b".into(),
            "offline" => {
                d.online(2);
            }
            "expiry" => after += Duration::from_secs(120),
            "cancel" => c.pending.as_mut().unwrap().stopping = true,
            "settled" => c.pending = None,
            "ticket" => c.pending.as_mut().unwrap().ticket = "other".into(),
            "admission" => c.pending.as_mut().unwrap().admission = "other".into(),
            "unreadable" => c.history_unavailable = true,
            "lost" | "failed" => {
                let cmd = p.trace.as_mut().unwrap().decide(&d, true, now).unwrap();
                if case == "failed" {
                    assert!(p.failed(&cmd));
                }
                after += Duration::from_secs(13);
            }
            _ => unreachable!(),
        }
        p.sync(&d, after);
        assert!(p.trace.is_none(), "{case}");
        p.trace_event(&d, &status(true), after);
        assert!(p.trace.is_none());
    }
}
