use super::*;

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

fn pair(commands: &[Value], python: bool, stale: bool, revision: u64) -> [Value; 2] {
    assert_eq!(commands[0]["type"], "tools:get");
    assert_eq!(commands[1]["type"], "chat:runtime:get");
    assert_ne!(commands[0]["request_id"], commands[1]["request_id"]);
    let hint = stale.then(|| json!({"reason":"stale_catalog_release"}));
    let catalog = json!({"rebase_hint":hint,"chat_id":"a","schema":"variant1.astb.catalog-status.v1","source":"native","mutation_effective_enabled":false,"exists":true,"control_generation":7,
        "mount_revision":revision,"rebase_required":stale,"selected_category_id":"build","catalog_release_id":if stale{"old"}else{"now"},
        "current_catalog_release_id":"now","catalog_index":[
            {"alias":"read_file","category_id":"build","enabled":!stale},{"alias":"web_search","category_id":"explore","enabled":false}]});
    let kernel = if python {
        json!({"state":"ready","generation":7})
    } else {
        json!({"state":"absent","generation":0})
    };
    [
        json!({"type":"tools","request_id":commands[0]["request_id"],"chat_id":"a","catalog":catalog}),
        json!({"type":"chat:runtime","request_id":commands[1]["request_id"],"id":"a","session_id":"a","runtime":{
        "chat_id":"a","busy":false,"active_run_id":null,"mutation_authority_revision":10,"kernel":kernel}}),
    ]
}

fn receive(t: &mut Tools, d: &Deck, msgs: [Value; 2], now: Instant) {
    for msg in msgs {
        assert!(t.receive(d, &msg, now));
    }
}

fn review(d: &mut Deck, now: Instant, python: bool, stale: bool) -> Tools {
    let mut t = Tools::default();
    let [a, b] = pair(&t.update(d, true, now), python, stale, 3);
    assert!(t.receive(d, &b, now));
    assert!(t.snapshot.is_none());
    assert!(t.receive(d, &a, now));
    assert!(!t.confirming());
    assert!(t.confirm(d, now).is_none());
    let frames = pair(&t.load(d, true, now), python, stale, 3);
    receive(&mut t, d, frames, now);
    assert!(t.confirming());
    t
}

#[test]
fn paired_reads_validate_both_ids_owner_and_kernel() {
    let mut d = deck();
    let now = Instant::now();
    for path in [
        "/chat_id",
        "/catalog/schema",
        "/catalog/chat_id",
        "/catalog/control_generation",
        "/catalog/exists",
        "/catalog/catalog_index/0/enabled",
    ] {
        let mut t = Tools::default();
        let [mut a, b] = pair(&t.update(&mut d, true, now), false, false, 3);
        *a.pointer_mut(path).unwrap() = json!("b");
        assert!(t.receive(&d, &a, now));
        assert!(!t.receive(&d, &b, now));
        assert!(t.snapshot.is_none());
        assert!(!t.waiting());
    }
    for path in [
        "/session_id",
        "/id",
        "/runtime/chat_id",
        "/runtime/kernel/generation",
        "/runtime/busy",
        "/runtime/mutation_authority_revision",
    ] {
        let mut t = Tools::default();
        let [a, mut b] = pair(&t.update(&mut d, true, now), false, false, 3);
        *b.pointer_mut(path).unwrap() = json!("b");
        receive(&mut t, &d, [a, b], now);
        assert!(t.snapshot.is_none());
    }
    let mut t = Tools::default();
    let [a, mut b] = pair(&t.update(&mut d, true, now), true, false, 3);
    let mut other = a.clone();
    other["request_id"] = "other".into();
    assert!(!t.receive(&d, &other, now));
    b["runtime"]["kernel"]["generation"] = json!(8);
    receive(&mut t, &d, [a, b], now);
    assert!(t.load(&d, true, now).is_empty());
}

#[test]
fn no_changes_if_the_reviewed_catalog_or_authority_moved() {
    let mut d = deck();
    let now = Instant::now();
    for path in [
        "/catalog/mount_revision",
        "/catalog/control_generation",
        "/runtime/mutation_authority_revision",
        "/runtime/kernel/generation",
    ] {
        let mut t = Tools::default();
        let frames = pair(&t.update(&mut d, true, now), true, false, 5);
        receive(&mut t, &d, frames, now);
        let mut frames = pair(&t.load(&d, true, now), true, false, 5);
        *frames[usize::from(path.starts_with("/runtime"))]
            .pointer_mut(path)
            .unwrap() = json!(29);
        receive(&mut t, &d, frames, now);
        assert_eq!(t.note, STALE);
        assert!(t.confirm(&d, now).is_none());
    }
}

#[test]
fn confirmation_cannot_survive_dismiss_pause_switch_or_timeout() {
    let now = Instant::now();
    let mut d = deck();
    let mut t = review(&mut d, now, false, false);
    t.cancel();
    assert!(t.confirm(&d, now).is_none());
    let mut t = review(&mut d, now, false, false);
    t.update(&mut d, false, now);
    assert!(t.confirm(&d, now).is_none());
    let mut t = review(&mut d, now, false, false);
    assert!(t.confirm(&d, now + Duration::from_secs(30)).is_none());
    let mut t = review(&mut d, now, false, false);
    d.epoch += 1;
    assert!(t.confirm(&d, now).is_none());
    let mut t = review(&mut d, now, false, false);
    d.chats.get_mut("a").unwrap().draft = "start".into();
    assert!(d.submit().is_some());
    assert!(t.confirm(&d, now).is_none());
    assert!(t.update(&mut d, true, now).is_empty());
    assert!(t.snapshot.is_none());
    let mut d = deck();
    let mut t = review(&mut d, now, false, false);
    d.active = "b".into();
    d.chats.entry("b".into()).or_default().loaded = true;
    assert!(t.confirm(&d, now).is_none());
}

#[test]
fn closing_python_cannot_implicitly_rebase() {
    let mut d = deck();
    let now = Instant::now();
    let mut t = review(&mut d, now, true, true);
    let release = t.confirm(&d, now).unwrap();
    assert_eq!(
        release,
        json!({"type":"kernel:release","chat_id":"a","generation":7,"request_id":release["request_id"]})
    );
    assert!(t.confirm(&d, now).is_none());
    let reply = json!({"type":"kernel:release:result","request_id":release["request_id"],"ok":true,"chat_id":"a","result":{"status":"closed"}});
    assert!(t.receive(&d, &reply, now));
    assert!(!t.receive(&d, &reply, now));
    let cmds = t.update(&mut d, true, now);
    assert!(cmds.iter().all(|v| matches!(
        v["type"].as_str().unwrap(),
        "tools:get" | "chat:runtime:get" | "chat:context" | "kernel:inventory:get"
    )));
    receive(&mut t, &d, pair(&cmds, false, true, 3), now);
    assert_eq!(t.snapshot.as_ref().unwrap().action(), Some(Change::Rebase));
    assert!(t.confirm(&d, now).is_none());
}

#[test]
fn reset_and_rebase_confirm_only_the_displayed_release_once() {
    let now = Instant::now();
    for stale in [false, true] {
        let mut d = deck();
        let mut t = review(&mut d, now, false, stale);
        let cmd = t.confirm(&d, now).unwrap();
        let event = if stale {
            "chat:runtime:catalog:rebase"
        } else {
            "chat:runtime:catalog:reset"
        };
        assert_eq!(
            cmd,
            json!({"type":event,"id":"a","request_id":cmd["request_id"],"confirmed":true,
            "expected_generation":7,"expected_mount_revision":3,"expected_release_id":if stale{"old"}else{"now"},"target_release_id":"now"})
        );
        assert!(t.confirm(&d, now).is_none());
        assert!(t.load(&d, true, now).is_empty());
        let result = json!({"chat_id":"a","catalog_release_id":"now","mount_revision":4,"changed":true,"rebased_from":"old","mutation_reset":{"ok":true,"preserved":true}});
        assert!(t.receive(&d,&json!({"type":format!("{event}:done"),"id":"a","request_id":cmd["request_id"],"result":result}),now));
        assert!(t.note.contains(if stale {
            "current tool catalog"
        } else {
            "preserved"
        }));
        assert!(t.snapshot.is_none());
        let next = t.update(&mut d, true, now);
        assert_ne!(next[0]["request_id"], cmd["request_id"]);
        receive(&mut t, &d, pair(&next, false, false, 4), now);
        assert!(!t.confirming());
        assert_eq!(t.snapshot.as_ref().unwrap().catalog.revision, 4);
    }
}

#[test]
fn dropped_receipts_and_disconnect_do_not_replay_changes() {
    let now = Instant::now();
    for interruption in ["late", "wrong_owner", "rejected", "offline", "dropped"] {
        let mut d = deck();
        let mut t = review(&mut d, now, false, false);
        let cmd = t.confirm(&d, now).unwrap();
        let mut ack = json!({"type":"chat:runtime:catalog:reset:rejected","id":"a","request_id":cmd["request_id"],"error":"stale_catalog","may_have_applied":true});
        match interruption {
            "late" => {
                assert!(t.update(&mut d, true, now + TIMEOUT).is_empty());
                assert!(!t.receive(&d, &ack, now));
            }
            "wrong_owner" => {
                ack["id"] = "b".into();
                ack["may_have_applied"] = false.into();
                assert!(t.receive(&d, &ack, now));
            }
            "rejected" => assert!(t.receive(&d, &ack, now)),
            "offline" => {
                d.offline();
                t.update(&mut d, true, now);
                d.online(6);
            }
            _ => assert!(t.failed(&cmd)),
        }
        assert!(!t.writing());
        if interruption == "offline" {
            assert_eq!(d.chats["a"].notice, UNCERTAIN);
        } else if interruption != "dropped" {
            assert_eq!(t.note, UNCERTAIN);
        }
        assert!(t.confirm(&d, now).is_none());
        assert!(t.update(&mut d, true, now).iter().all(|v| matches!(
            v["type"].as_str().unwrap(),
            "tools:get" | "chat:runtime:get" | "chat:context" | "kernel:inventory:get"
        )));
    }
}

#[test]
fn live_reset_requires_explicit_current_host_support_and_same_generation() {
    let now = Instant::now();
    let mut d = deck();
    for (supported, stale, generation, expected) in [
        (json!(true), false, 7, Some(Change::Reset)),
        (json!(true), true, 7, Some(Change::Release)),
        (json!(true), false, 8, None),
        (json!(false), false, 7, Some(Change::Release)),
        (json!("true"), false, 7, Some(Change::Release)),
    ] {
        let mut t = Tools::default();
        for second in [false, true] {
            let req = if second {
                t.load(&d, true, now)
            } else {
                t.update(&mut d, true, now)
            };
            let [mut a, mut b] = pair(&req, true, stale, 3);
            a["catalog"]["idle_reset_supported"] = supported.clone();
            b["runtime"]["kernel"]["generation"] = generation.into();
            receive(&mut t, &d, [a, b], now);
            let s = t.snapshot.as_ref().unwrap();
            assert_eq!(s.action(), expected);
            assert_eq!(s.live_reset(), expected == Some(Change::Reset));
            if expected.is_none() {
                break;
            }
        }
        assert_eq!(
            t.confirm(&d, now).map(|v| v["type"].clone()),
            expected.map(|v| json!(v.event()))
        );
    }
}

#[test]
fn newer_authority_or_a_turn_revokes_pending_consent_only_for_its_owner() {
    let mut d = deck();
    let now = Instant::now();
    for signal in [
        json!({"type":"chat:runtime","id":"a","runtime":{"chat_id":"a","busy":true,"active_run_id":"new","mutation_authority_revision":11}}),
        json!({"type":"tools","chat_id":"a","request_id":"peer","catalog":{"mount_revision":80}}),
        json!({"type":"start","session_id":"a"}),
        json!({"type":"run:settled","session_id":"a"}),
    ] {
        let mut tools = review(&mut d, now, false, false);
        assert!(!tools.receive(&d, &json!({"type":"start","session_id":"b"}), now));
        assert!(tools.confirming());
        assert!(!tools.receive(&d, &signal, now));
        assert!(!tools.confirming());
        assert!(tools.confirm(&d, now).is_none());
    }
}

fn repair_pair(commands: &[Value], reason: &str) -> [Value; 2] {
    let mut frames = pair(commands, false, true, 3);
    frames[0]["catalog"]["catalog_release_id"] = "now".into();
    frames[0]["catalog"]["rebase_hint"]["reason"] = reason.into();
    frames
}

#[test]
fn a_same_release_repair_requires_the_reviewed_reason_and_archival_receipt() {
    let mut d = deck();
    let now = Instant::now();
    for reason in ["stale_mutation_overlay", "legacy_catalog_changed"] {
        for preserved in [true, false] {
            let mut t = Tools::default();
            let frames = repair_pair(&t.update(&mut d, true, now), reason);
            receive(&mut t, &d, frames, now);
            let frames = repair_pair(&t.load(&d, true, now), reason);
            receive(&mut t, &d, frames, now);
            assert!(t.confirming());
            let cmd = t.confirm(&d, now).unwrap();
            assert_eq!(cmd["expected_rebase_reason"], reason);
            assert_eq!(cmd["type"], "chat:runtime:catalog:rebase");
            assert_eq!(cmd["expected_release_id"], cmd["target_release_id"]);
            let result = json!({"chat_id":"a","catalog_release_id":"now","mount_revision":4,"changed":true,
                "rebased_from":"now","mutation_evidence_preserved":preserved,"mutation_state_discarded":false,(reason):true});
            assert!(t.receive(
                &d,
                &json!({"type":"chat:runtime:catalog:rebase:done","id":"a",
            "request_id":cmd["request_id"],"result":result}),
                now
            ));
            if preserved {
                assert!(t.note.contains("archived") && t.note.contains("off"));
            } else {
                assert_eq!(t.note, UNCERTAIN);
            }
        }
    }
}

#[test]
fn changing_just_the_repair_reason_invalidates_consent() {
    let mut d = deck();
    let now = Instant::now();
    for reason in [
        "stale_mutation_overlay",
        "stale_catalog_release",
        "unknown",
        "",
    ] {
        let mut t = Tools::default();
        let frames = repair_pair(&t.update(&mut d, true, now), "legacy_catalog_changed");
        receive(&mut t, &d, frames, now);
        let frames = repair_pair(&t.load(&d, true, now), reason);
        assert!(t.receive(&d, &frames[0], now));
        t.receive(&d, &frames[1], now);
        assert!(!t.confirming() && t.confirm(&d, now).is_none());
    }
}
