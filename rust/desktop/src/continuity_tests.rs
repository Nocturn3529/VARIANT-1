use super::*;

const SECRET: &str = "ephemeral-token";

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(5);
    d.active = "a".into();
    let c = d.chats.entry("a".into()).or_default();
    c.loaded = true;
    c.controls.synced = true;
    c.goals.synced = true;
    d
}

fn reply(id: &Value, mode: &str, revision: u64) -> Value {
    let mut saved =
        json!({"runtime_chat_id":"a","schema":"variant1.kernel-continuity-policy.v1","mode":mode});
    if revision > 0 {
        saved["revision"] = json!(revision);
    }
    let mut policy = json!({"runtime_chat_id":"a","schema":"variant1.kernel-continuity-policy-state.v1",
        "source":"global_default","defaults":{"checkpoint_enabled":true,"restore_on_boot":false},
        "effective":{"checkpoint_enabled":true,"restore_on_boot":false}});
    match mode {
        "override" => {
            policy["source"] = "chat_override".into();
            saved["checkpoint_enabled"] = false.into();
            saved["restore_on_boot"] = false.into();
            policy["effective"]["checkpoint_enabled"] = false.into();
        }
        "inherit" => {
            if revision == 0 {
                saved = Value::Null;
            }
        }
        "unavailable" => {
            policy["source"] = "global_fallback".into();
            policy["effective"]["checkpoint_enabled"] = false.into();
            saved["reason"] = UNVERIFIED.into();
            policy["recovery"] = json!({"reason":UNVERIFIED,"generation":0,"expected_revision":revision,
                "expires_at_ms":unix_ms().unwrap()+119_000,"proof":SECRET});
        }
        _ => unreachable!(),
    }
    policy["override"] = saved;
    json!({"type":"kernel:accepted","schema":"variant1.kernel-command.v1","chat_id":"a","operation":"continuity.get",
        "request_id":id,"result":{"schema":"variant1.kernel-continuity.v1","runtime_chat_id":"a","policy":policy}})
}

fn pair(c: &mut Continuity, d: &mut Deck, t: Instant, mode: &str, rev: u64) -> [Value; 2] {
    let reads = c.update(d, true, t);
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0]["type"], "kernel:continuity:get");
    assert_eq!(reads[1]["type"], "chat:runtime:get");
    assert_eq!(reads[0]["chat_id"], "a");
    assert_eq!(reads[1]["id"], "a");
    assert_ne!(reads[0]["request_id"], reads[1]["request_id"]);
    [
        reply(&reads[0]["request_id"], mode, rev),
        json!({"type":"chat:runtime","id":"a",
        "request_id":reads[1]["request_id"],"runtime":{"chat_id":"a","busy":false,
        "active_run_id":null,"kernel":{"state":"absent","generation":0}}}),
    ]
}

fn load(mode: &str, rev: u64) -> (Continuity, Deck, Instant) {
    let (mut c, mut d, t) = (Continuity::default(), deck(), Instant::now());
    assert!(c.update(&mut d, false, t).is_empty());
    for m in pair(&mut c, &mut d, t, mode, rev).iter().rev() {
        assert!(c.receive(&d, m, t));
    }
    assert!(!c.waiting() && c.policy.is_some());
    (c, d, t)
}

#[test]
fn normal_controls_require_review_and_send_only_the_selected_mode() {
    for (action, save, restore) in [
        (Change::Set(Setting::Off), false, false),
        (Change::Set(Setting::Save), true, false),
        (Change::Set(Setting::Restore), true, true),
    ] {
        let (mut c, d, t) = load("inherit", 0);
        assert!(c.confirm(&d, t).is_none());
        c.review(&d, action, t);
        c.cancel();
        assert!(c.confirm(&d, t).is_none());
        c.review(&d, action, t);
        let w = c.confirm(&d, t).unwrap();
        assert_eq!(
            w,
            json!({"type":"kernel:continuity:set","chat_id":"a","request_id":w["request_id"],
            "expected_revision":0,"generation":0,"checkpoint_enabled":save,"restore_on_boot":restore})
        );
        assert!(c.confirm(&d, t).is_none());
    }
    let (mut c, d, t) = load("override", 6);
    c.review(&d, Change::Defaults, t);
    let w = c.confirm(&d, t).unwrap();
    assert_eq!(
        w,
        json!({"type":"kernel:continuity:set","chat_id":"a","request_id":w["request_id"],
        "generation":0,"expected_revision":6,"inherit_defaults":true})
    );
    let mut ack = reply(&w["request_id"], "inherit", 7);
    ack["operation"] = "continuity.set".into();
    assert!(c.receive(&d, &ack, t));
    assert!(c.note.contains("saved") && c.policy.is_none());
}

#[test]
fn unsigned_settings_allow_only_explicit_reset_then_a_fresh_read() {
    for revision in [0, 7] {
        let (mut c, mut d, t) = load("unavailable", revision);
        for action in [
            Change::Defaults,
            Change::Set(Setting::Off),
            Change::Set(Setting::Restore),
        ] {
            c.review(&d, action, t);
            assert!(c.reviewing().is_none());
        }
        c.review(&d, Change::Recover, t);
        let w = c.confirm(&d, t).unwrap();
        assert!(c.policy.is_none());
        assert_eq!(
            w,
            json!({"type":"kernel:continuity:set","chat_id":"a","request_id":w["request_id"],
            "expected_revision":revision,"generation":0,"checkpoint_enabled":false,"restore_on_boot":false,"recovery_proof":SECRET})
        );
        let mut ack = reply(&w["request_id"], "override", revision + 1);
        ack["operation"] = "continuity.set".into();
        assert!(c.receive(&d, &ack, t));
        assert!(c.note.contains("Reset") && !c.note.contains(SECRET));
        assert!(!c.receive(&d, &ack, t));
        for msg in pair(&mut c, &mut d, t, "override", revision + 1) {
            assert!(c.receive(&d, &msg, t));
        }
        assert!(!c.policy.as_ref().unwrap().offers(Change::Recover));
        assert!(c.update(&mut d, true, t).is_empty());
    }
}

#[test]
fn missing_foreign_expired_and_inconsistent_reviews_cannot_write() {
    for (path, value) in [
        ("/chat_id", json!("b")),
        ("/result/runtime_chat_id", json!("b")),
        ("/result/policy/runtime_chat_id", json!("b")),
        ("/result/policy/override/runtime_chat_id", json!("b")),
        (
            "/result/policy/override/reason",
            json!("continuity_policy_evidence_invalid"),
        ),
        ("/result/policy/recovery/generation", json!(3)),
        ("/result/policy/recovery/expected_revision", json!(1)),
        ("/result/policy/recovery/expires_at_ms", json!(0)),
        ("/result/policy/recovery/proof", json!("")),
        ("/result/policy/recovery", Value::Null),
        ("/result/policy/effective/checkpoint_enabled", json!(true)),
    ] {
        let (mut c, mut d, t) = (Continuity::default(), deck(), Instant::now());
        let [mut read, runtime] = pair(&mut c, &mut d, t, "unavailable", 0);
        *read.pointer_mut(path).unwrap() = value;
        c.receive(&d, &read, t);
        c.receive(&d, &runtime, t);
        for choice in [Change::Recover, Change::Defaults, Change::Set(Setting::Off)] {
            c.review(&d, choice, t);
            assert!(c.confirm(&d, t).is_none(), "{path}");
        }
    }
}

#[test]
fn switching_disconnect_busy_generation_and_timeout_clear_confirmation() {
    for case in 0..8 {
        let (mut c, mut d, t) = load("unavailable", 1);
        c.review(&d, Change::Recover, t);
        assert!(c.reviewing().is_some());
        let mut now = t;
        match case {
            0 => d.active = "b".into(),
            1 => d.epoch += 1,
            2 => d.chats.get_mut("a").unwrap().controls.synced = false,
            3 => now += Duration::from_secs(31),
            4 => now += Duration::from_secs(121),
            5 => {
                c.receive(
                    &d,
                    &json!({"type":"chat:runtime","id":"a","runtime":{"chat_id":"a","busy":false,
                "active_run_id":null,"kernel":{"state":"ready","generation":1}}}),
                    now,
                );
            }
            6 => c.refresh(),
            _ => (),
        }
        let requests = c.update(&mut d, case != 7, now);
        assert!(
            !requests
                .iter()
                .any(|r| r["type"] == "kernel:continuity:set")
        );
        assert!(c.confirm(&d, now).is_none());
        assert!(c.reviewing().is_none());
        if case == 4 {
            assert!(c.policy.is_none());
        }
    }
}

#[test]
fn lost_failed_stale_or_wrong_receipts_never_resend_or_report_success() {
    for case in 0..6 {
        let (mut c, mut d, t) = load("unavailable", 3);
        c.review(&d, Change::Recover, t);
        let w = c.confirm(&d, t).unwrap();
        let mut ack = reply(&w["request_id"], "override", 4);
        ack["operation"] = "continuity.set".into();
        match case {
            0 => ack["chat_id"] = "b".into(),
            1 => ack["result"]["policy"]["override"]["revision"] = json!(3),
            2 => {
                ack["type"] = "kernel:rejected".into();
                ack["reason_code"] = "continuity_policy_stale".into();
            }
            3 => {
                assert!(c.failed(&w));
            }
            4 => {
                c.update(&mut d, false, t);
            }
            _ => (),
        }
        if case <= 2 {
            assert!(c.receive(&d, &ack, t));
        }
        let reads = c.update(&mut d, true, t + TIMEOUT);
        assert!(!c.note.contains("Reset") && !c.note.contains(SECRET));
        assert!(
            !reads
                .iter()
                .any(|r| r["type"] == "kernel:continuity:set" || r.to_string().contains(SECRET))
        );
        assert!(!c.receive(&d, &ack, t + TIMEOUT));
        assert!(c.confirm(&d, t + TIMEOUT).is_none());
    }
}

#[test]
fn runtime_generation_is_bound_even_if_the_chat_changes_during_a_read() {
    for case in 0..6 {
        let (mut c, mut d, t) = (Continuity::default(), deck(), Instant::now());
        let [policy, mut runtime] = pair(&mut c, &mut d, t, "inherit", 0);
        runtime["runtime"]["kernel"] = json!({"state":"ready","generation":13,"queued_cells":0});
        match case {
            0 => runtime["runtime"]["kernel"]["queued_cells"] = 1.into(),
            1 => runtime["runtime"]["configuration_pending"] = true.into(),
            2 => runtime["session_id"] = "b".into(),
            3 => runtime["runtime"]["active_run_id"] = "run".into(),
            _ => (),
        }
        assert!(c.receive(&d, &runtime, t));
        if case == 4 {
            let mut later = runtime.clone();
            later["request_id"] = "another".into();
            later["runtime"]["kernel"]["generation"] = 14.into();
            assert!(!c.receive(&d, &later, t));
        }
        c.receive(&d, &policy, t);
        c.review(&d, Change::Set(Setting::Restore), t);
        let cmd = c.confirm(&d, t);
        if case == 5 {
            assert_eq!(cmd.unwrap()["generation"], 13);
        } else {
            assert!(cmd.is_none());
        }
    }
}
