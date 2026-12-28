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

fn held(d: &mut Deck, revision: u64, state: &str) {
    d.bind_origin("attach_queue");
    d.ingest(json!({"type":"chat:queue_snapshot","schema":"variant1.input-queue.v1",
        "session_id":"a","revision":revision,"items":[
            {"ticket_id":"first","text":"Private steer","state":"parked","chat_id":"a","delivery":"steer"},
            {"ticket_id":"later","text":"Private follow-up","state":state,"chat_id":"a","delivery":"follow_up"}
        ]}));
}

fn parked_review(d: &mut Deck, now: Instant, reason: &str, proof: Value) -> Tools {
    let mut tools = Tools::default();
    held(d, 8, "parked");
    assert!(available(d) && !idle(d));
    let responses = |commands: &[Value]| {
        if reason == "stale_catalog_release" {
            pair(commands, false, true, 3)
        } else {
            repair_pair(commands, reason)
        }
    };
    let commands = tools.update(d, true, now);
    assert!(commands[0].get("parked_queue").is_none());
    receive(&mut tools, d, responses(&commands), now);
    assert_eq!(tools.snapshot.as_ref().unwrap().parked_count(), 2);
    let commands = tools.load(d, true, now);
    assert_eq!(commands[0]["chat_id"], "a");
    assert_eq!(
        commands[0]["parked_queue"],
        json!({"revision":8,"tickets":["first","later"]})
    );
    assert!(!json!(commands).to_string().contains("Private"));
    let [mut a, b] = responses(&commands);
    if !proof.is_null() {
        a["parked_review"] = proof;
    }
    receive(&mut tools, d, [b, a], now);
    tools
}

fn proof() -> Value {
    json!({"review_id":"once", "mutation_revision":10,
        "queue":{"revision":8,"tickets":["first","later"]}})
}

#[test]
fn parked_rebase_only_sends_the_approved_repair_and_keeps_continue_separate() {
    let now = Instant::now();
    for reason in [
        "stale_catalog_release",
        "legacy_catalog_changed",
        "stale_mutation_overlay",
    ] {
        let mut d = deck();
        let mut tools = parked_review(&mut d, now, reason, proof());
        let command = tools.confirm(&d, now).unwrap();
        assert_eq!(command["type"], "chat:runtime:catalog:rebase");
        assert_eq!(command["expected_rebase_reason"], reason);
        assert_eq!(command["parked_review"], proof());
        assert_eq!(command["confirmed"], true);
        assert!(!command.to_string().contains("Private"));
        assert!(tools.confirm(&d, now).is_none());
        let repair = reason != "stale_catalog_release";
        let receipt = json!({"type":"chat:runtime:catalog:rebase:done","id":"a","request_id":command["request_id"],
            "result":{"chat_id":"a","changed":true,"mount_revision":4,"catalog_release_id":"now",
            "rebased_from":command["expected_release_id"], "mutation_evidence_preserved":repair,
            "mutation_state_discarded":!repair,(reason):true,"parked_review":proof()}});
        assert!(tools.receive(&d, &receipt, now));
        assert!(
            tools
                .note
                .contains(if repair { "repaired" } else { "current" })
        );
        assert!(tools.update(&mut d, true, now).iter().all(|cmd| {
            matches!(
                cmd["type"].as_str(),
                Some("tools:get" | "chat:runtime:get" | "chat:context" | "kernel:inventory:get")
            )
        }));
        assert!(d.chats["a"].pending.is_none());
        assert_eq!(d.chats["a"].controls.items.len(), 2);
        let cmd = d
            .turn_action(crate::deck::turns::Action::Continue("later".into()))
            .unwrap();
        assert_eq!(cmd["type"], "chat:queue:continue");
        assert_eq!(cmd["expected_revision"], 8);
    }
}

#[test]
fn parked_repair_requires_current_review_revision_queue_and_owner() {
    let now = Instant::now();
    for path in [
        "/queue/revision",
        "/queue/tickets/1",
        "/mutation_revision",
        "/review_id",
        "",
    ] {
        let mut d = deck();
        let mut forged = proof();
        *forged.pointer_mut(path).unwrap() = Value::Null;
        let mut tools = parked_review(&mut d, now, "stale_catalog_release", forged);
        assert!(!tools.confirming() && tools.confirm(&d, now).is_none());
    }
    for change in ["queue", "refresh", "owner", "goal", "window"] {
        let mut d = deck();
        let mut tools = parked_review(&mut d, now, "stale_catalog_release", proof());
        assert!(tools.confirming());
        match change {
            "queue" => held(&mut d, 9, "parked"),
            "refresh" => assert!(!d.refresh_control_state().is_empty()),
            "owner" => d.epoch += 1,
            event => {
                let kind = if event == "goal" {
                    "goal:updated"
                } else {
                    "chat:window:state"
                };
                tools.receive(&d, &json!({"type":kind,"session_id":"a"}), now);
            }
        }
        assert!(tools.confirm(&d, now).is_none());
    }
}

#[test]
fn parked_eligibility_does_not_relax_reset_live_kernel_or_mixed_queue_guards() {
    let now = Instant::now();
    for (python, stale) in [(true, true), (true, false), (false, false)] {
        let mut d = deck();
        held(&mut d, 8, "parked");
        let mut tools = Tools::default();
        let frames = pair(&tools.update(&mut d, true, now), python, stale, 3);
        receive(&mut tools, &d, frames, now);
        assert!(tools.snapshot.as_ref().unwrap().action().is_none());
        assert!(tools.load(&d, true, now).is_empty());
    }
    for state in ["queued", "resume_queued", "preparing", "selected"] {
        let mut d = deck();
        held(&mut d, 8, state);
        assert!(!available(&d));
        assert!(Tools::default().update(&mut d, true, now).is_empty());
    }
}
