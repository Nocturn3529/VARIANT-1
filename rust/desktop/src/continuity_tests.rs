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

fn reference() -> String {
    format!("artifact://sha256/{}", "a".repeat(64))
}

fn candidate() -> Value {
    json!({"reason":"legacy_checkpoint_catalog_mismatch","generation":0,
        "checkpoint_generation":7, "capsule_ref": reference()})
}

fn restore_pair(c: &mut Continuity, d: &mut Deck, t: Instant) -> [Value; 2] {
    let [mut settings, runtime] = pair(c, d, t, "inherit", 0);
    let result = &mut settings["result"];
    result["restore_candidate"] = candidate();
    for source in ["effective", "defaults"] {
        result["policy"][source]["restore_on_boot"] = true.into();
    }
    [settings, runtime]
}

fn checkpoint() -> (Continuity, Deck, Instant) {
    let (mut c, mut d, t) = (Continuity::default(), deck(), Instant::now());
    for reply in restore_pair(&mut c, &mut d, t) {
        assert!(c.receive(&d, &reply, t));
    }
    assert!(c.can_inspect());
    assert!(c.update(&mut d, true, t).is_empty());
    assert!(c.confirm_restore(&d, t).is_none());
    (c, d, t)
}

fn inspected(c: &mut Continuity, d: &Deck, t: Instant) -> Value {
    let request = c.inspect(d, t).unwrap();
    assert_eq!(
        request,
        json!({"type":"kernel:capsule:inspect","request_id":request["request_id"],"chat_id":"a",
        "capsule_ref":reference(),"generation":0,"for_recovery":true})
    );
    assert!(c.inspect(d, t).is_none());
    let mut preview = candidate();
    for (k, v) in json!({"schema":"variant1.checkpoint-restore-review.v1",
        "review_id":"b".repeat(48), "chat_id":"a","target_generation":9,
        "values":7,"excluded_values":3,"source_catalog_release_id":"legacy_2.4",
        "target_catalog_release_id":"native-2", "mount_revision":4,"workspace_revision":0,
        "expires_in_ms":30_000})
    .as_object()
    .unwrap()
    {
        preview[k] = v.clone();
    }
    json!({"type":"kernel:accepted","schema":"variant1.kernel-command.v1","chat_id":"a",
        "request_id":request["request_id"],"operation":"capsule.inspect","result":{"review":preview}})
}

fn restored(c: &mut Continuity, d: &Deck, t: Instant) -> Value {
    let preview = inspected(c, d, t);
    assert!(c.receive(d, &preview, t));
    assert!(!c.receive(d, &preview, t));
    let request = c.confirm_restore(d, t).unwrap();
    assert_eq!(
        request,
        json!({"type":"kernel:capsule:restore","request_id":request["request_id"],"chat_id":"a",
        "capsule_ref":reference(),"generation":0,"require_compatible":true,"review_id":"b".repeat(48)})
    );
    assert_ne!(request["request_id"], preview["request_id"]);
    assert!(c.writing() && c.preview().is_none() && c.confirm_restore(d, t).is_none());
    json!({"type":"kernel:accepted","schema":"variant1.kernel-command.v1","chat_id":"a",
        "request_id":request["request_id"],"operation":"capsule.restore",
        "result":{"schema":"variant1.checkpoint-restore.v1","chat_id":"a","capsule_ref":reference(),
            "kernel_generation":9,"restored_count":6,"skipped_count":1,"lineage_persisted":true}})
}

#[test]
fn only_an_idle_absent_session_with_verified_mismatch_can_offer_review() {
    for case in 0..10 {
        let (mut c, mut d, t) = (Continuity::default(), deck(), Instant::now());
        let [mut settings, mut runtime] = restore_pair(&mut c, &mut d, t);
        let can = &mut settings["result"]["restore_candidate"];
        match case {
            0 => can["reason"] = "other".into(),
            1 => can["generation"] = 1.into(),
            2 => can["checkpoint_generation"] = 0.into(),
            3 => can["capsule_ref"] = "artifact://sha256/short".into(),
            4 => can["capsule_ref"] = format!("artifact://sha256/{}", "F".repeat(64)).into(),
            5 => can["capsule_ref"] = format!("file:///{}", "a".repeat(64)).into(),
            6 => *can = Value::Null,
            7 => runtime["runtime"]["kernel"] = json!({"state":"ready","generation":5}),
            8 => settings = reply(&settings["request_id"], "inherit", 0),
            _ => {
                for s in ["defaults", "effective"] {
                    settings["result"]["policy"][s]["restore_on_boot"] = false.into();
                }
            }
        }
        for r in [runtime, settings] {
            assert!(c.receive(&d, &r, t));
        }
        assert!(c.policy.is_some() && !c.can_inspect());
        assert!(c.inspect(&d, t).is_none());
        c.review(&d, Change::Set(Setting::Off), t);
        assert!(c.reviewing().is_some());
    }
}

#[test]
fn checkpoint_review_is_separate_from_policy_and_cancelled_by_navigation_or_expiry() {
    for case in 0..9 {
        let (mut c, mut d, t) = checkpoint();
        c.review(&d, Change::Set(Setting::Save), t);
        assert!(c.inspect(&d, t).is_none());
        c.cancel();
        let r = inspected(&mut c, &d, t);
        assert!(c.receive(&d, &r, t + Duration::from_secs(5)));
        let preview = c.preview().unwrap();
        assert_eq!(
            (
                preview.checkpoint,
                preview.target,
                preview.values,
                preview.excluded
            ),
            (7, 9, 7, 3)
        );
        c.review(&d, Change::Set(Setting::Off), t);
        assert!(c.reviewing().is_none() && c.inspect(&d, t).is_none());
        let deadline = t + Duration::from_secs(30);
        match case {
            0 => c.cancel(),
            1 => c.refresh(),
            2 => {
                c.update(&mut d, false, t);
            }
            3 => {
                d.epoch += 1;
            }
            4 => {
                d.active = "b".into();
            }
            5 => {
                c.update(&mut d, true, deadline);
            }
            6 => {
                assert!(c.confirm_restore(&d, deadline).is_none());
            }
            7 => {
                d.chats.get_mut("a").unwrap().controls.synced = false;
            }
            _ => {
                assert!(!c.receive(&d,&json!({"type":"chat:runtime","id":"a","runtime":{
                    "chat_id":"a","active_run_id":null,"busy":false,"kernel":{"state":"ready","generation":1}}}),t));
            }
        }
        assert!(c.confirm_restore(&d, t).is_none() && c.preview().is_none());
        assert!(!c.receive(&d, &r, t));
        assert!(c.update(&mut d, true, deadline).iter().all(|v| matches!(
            v["type"].as_str(),
            Some("kernel:continuity:get" | "chat:runtime:get")
        )));
    }
}

#[test]
fn checkpoint_inspection_rejects_mismatched_stale_and_malformed_fields() {
    for (path, invalid) in [
        ("/schema", json!("v2")),
        ("/chat_id", json!("b")),
        ("/session_id", json!("b")),
        ("/type", json!("kernel:rejected")),
        ("/request_id", json!("old")),
        ("/operation", json!("capsule.restore")),
        ("/result/review/schema", json!("other")),
        ("/result/review/reason", json!("other")),
        ("/result/review/chat_id", json!("b")),
        ("/result/review/review_id", json!("A".repeat(48))),
        ("/result/review/review_id", json!("a".repeat(47))),
        ("/result/review/generation", json!(3)),
        ("/result/review/target_generation", json!(0)),
        ("/result/review/target_generation", json!(7)),
        ("/result/review/checkpoint_generation", json!(6)),
        ("/result/review/values", json!(-1)),
        ("/result/review/excluded_values", Value::Null),
        (
            "/result/review/capsule_ref",
            json!(format!("artifact://sha256/{}", "b".repeat(64))),
        ),
        ("/result/review/mount_revision", json!(false)),
        ("/result/review/workspace_revision", json!("2")),
        ("/result/review/source_catalog_release_id", json!("")),
        (
            "/result/review/source_catalog_release_id",
            json!("native-2"),
        ),
        ("/result/review/target_catalog_release_id", json!("v\n1")),
        (
            "/result/review/source_catalog_release_id",
            json!("x".repeat(513)),
        ),
        ("/result/review/expires_in_ms", json!(30001)),
        ("/result/review/expires_in_ms", json!(0)),
    ] {
        let (mut c, d, t) = checkpoint();
        let mut message = inspected(&mut c, &d, t);
        message["session_id"] = "a".into();
        *message.pointer_mut(path).unwrap() = invalid;
        c.receive(&d, &message, t);
        assert!(
            c.preview().is_none() && c.confirm_restore(&d, t).is_none(),
            "{path}"
        );
    }
}

#[test]
fn verified_restore_counts_only_saved_values_and_never_repeats_on_lineage_loss() {
    for saved in [true, false] {
        let (mut c, mut d, t) = checkpoint();
        let mut result = restored(&mut c, &d, t);
        result["result"]["lineage_persisted"] = saved.into();
        assert!(c.receive(&d, &result, t));
        let receipt = c.outcome.as_ref().unwrap();
        assert_eq!(
            (
                receipt.generation,
                receipt.restored,
                receipt.skipped,
                receipt.lineage_saved
            ),
            (9, 6, 1, saved)
        );
        assert!(!c.receive(&d, &result, t));
        assert!(c.confirm_restore(&d, t).is_none());
        let reads = c.update(&mut d, true, t);
        assert_eq!(reads.len(), 2);
        assert!(reads.iter().all(|v| matches!(
            v["type"].as_str(),
            Some("kernel:continuity:get" | "chat:runtime:get")
        )));
        assert!(c.update(&mut d, true, t).is_empty());
    }
}

#[test]
fn rejected_late_and_lost_checkpoint_results_are_never_replayed() {
    for case in 0..14 {
        let (mut c, mut d, t) = checkpoint();
        let mut reply = restored(&mut c, &d, t);
        match case {
            0 => reply["result"] = Value::Null,
            1 => reply["result"]["restored_count"] = 7.into(),
            2 => reply["result"]["lineage_persisted"] = Value::Null,
            3 => reply["result"]["kernel_generation"] = 1.into(),
            4 => reply["result"]["chat_id"] = "b".into(),
            5 => reply["result"]["capsule_ref"] = "other".into(),
            6 => reply["result"]["skipped_count"] = u64::MAX.into(),
            7 => reply["operation"] = "capsule.inspect".into(),
            8 => {
                reply["type"] = "kernel:rejected".into();
                reply["reason_code"] = "checkpoint_review_stale".into();
            }
            9 => {
                assert!(c.failed(&reply));
            }
            10 => {
                c.update(&mut d, false, t);
            }
            11 => {
                d.epoch += 1;
            }
            12 => {
                c.update(&mut d, true, t + Duration::from_secs(61));
            }
            _ => reply["request_id"] = "old".into(),
        }
        c.receive(&d, &reply, t);
        assert!(c.outcome.is_none());
        assert!(
            c.update(&mut d, true, t + Duration::from_secs(61))
                .iter()
                .all(|v| matches!(
                    v["type"].as_str(),
                    Some("kernel:continuity:get" | "chat:runtime:get")
                ))
        );
        assert!(c.confirm_restore(&d, t).is_none());
        assert!(!c.receive(&d, &reply, t));
        assert!(!c.note.contains(&"b".repeat(48)));
    }
}

#[test]
fn checkpoint_review_fits_narrow_panels_without_drawing_private_fields() {
    use eframe::egui::{Context, Pos2, RawInput, Rect, Shape, vec2};
    for width in [218., 295., 500.] {
        let (mut c, d, t) = checkpoint();
        let mut message = inspected(&mut c, &d, t);
        let source = "s".repeat(512);
        let target = "t".repeat(512);
        message["result"]["review"]["source_catalog_release_id"] = source.clone().into();
        message["result"]["review"]["target_catalog_release_id"] = target.clone().into();
        assert!(c.receive(&d, &message, t));
        let preview = c.preview().unwrap();
        let ctx = Context::default();
        let frame = || {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 2200.))),
                    ..Default::default()
                },
                |ui| {
                    let (cancel, apply) = preview.show(ui);
                    for hit in [cancel, apply] {
                        assert!(hit.rect.left() >= 0. && hit.rect.right() <= width);
                    }
                },
            )
        };
        frame().textures_delta.clear();
        let mut output = frame();
        output.textures_delta.clear();
        let mut labels = Vec::new();
        for item in output.shapes {
            if let Shape::Text(text) = item.shape {
                let bounds = text.visual_bounding_rect();
                assert!(bounds.right() <= width + 1., "{bounds:?} width={width}");
                let label = text.galley.text().to_string();
                assert!(!label.contains(&"b".repeat(48)) && !label.contains("artifact://"));
                labels.push(label);
            }
        }
        for label in [
            "Saved values",
            "Excluded at save",
            "Cancel",
            "Restore values",
            &source,
            &target,
        ] {
            assert!(
                labels.iter().any(|v| v == label),
                "Missing {label} at {width}"
            );
        }
    }
}
