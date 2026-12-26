use super::*;
use crate::deck::Deck;

#[path = "share_tests.rs"]
mod sharing;
#[path = "resize/tests.rs"]
mod sizing;
#[path = "split_tests.rs"]
mod split;
#[path = "input_tests.rs"]
mod typing;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(5);
    d.active = "alpha".into();
    for id in ["alpha", "beta"] {
        d.chats.entry(id.into()).or_default().loaded = true;
    }
    d
}

#[test]
fn no_command_on_open_or_reconnect() {
    let mut d = deck();
    let mut c = Console::default();
    let now = Instant::now();
    assert!(c.update(&mut d, false, now).is_none());
    c.open = true;
    for _ in 0..2 {
        assert_eq!(
            c.update(&mut d, true, now).unwrap()["type"],
            "execution:get"
        );
        assert!(c.start(&d, now).is_none());
        d.epoch += 1;
    }
}

fn record(kind: Kind, chat: &str, id: &str) -> Value {
    json!({"schema":format!("variant1.execution-{}.v1",kind.name()),"id":id,
        "owner":{"kind":"chat","id":chat,"scope":{"chat_id":chat}},"state":"running","revision":3,
        "pid":23,"output_cursor":0,"profile":"sh","transport":"posix_pty","capabilities":{"true_pty":true},
        "cwd":"/home/work","recipe":{"cwd":"/home/work","argv":["/usr/bin/test","private-argument"]}})
}

fn inventory(c: &mut Console, d: &mut Deck, t: Instant) -> Value {
    let scan = c.update(d, true, t).unwrap();
    assert_eq!(scan["type"], "execution:get");
    json!({"type":"execution:snapshot","guarded_controls":true,"schema":"variant1.execution-snapshot.v1",
        "request_id":scan["request_id"],"chat_id":"alpha","scope":{"chat_id":"alpha"},
        "terminals":[record(Kind::Terminal,"alpha","A")],"processes":[record(Kind::Process,"alpha","P")]})
}

fn connected() -> (Console, Deck, Instant) {
    let (mut c, mut d, t) = (
        Console {
            open: true,
            ..Console::default()
        },
        deck(),
        Instant::now(),
    );
    let snapshot = inventory(&mut c, &mut d, t);
    assert!(c.receive(&d, &snapshot, t));
    assert!(c.ready());
    (c, d, t)
}

#[test]
fn refuses_foreign_untrusted_or_repeated_session_rows() {
    for field in [
        "/chat_id",
        "/scope/chat_id",
        "/terminals/0/owner/scope/chat_id",
        "/terminals/0/owner/id",
        "/processes/0/owner/id",
        "/terminals/0/transport",
    ] {
        let (mut c, mut d, t) = (
            Console {
                open: true,
                ..Console::default()
            },
            deck(),
            Instant::now(),
        );
        let mut msg = inventory(&mut c, &mut d, t);
        *msg.pointer_mut(field).unwrap() = "beta".into();
        assert!(c.receive(&d, &msg, t));
        assert!(c.rows.is_empty() && !c.ready());
        assert!(c.start(&d, t).is_none());
    }
    let (mut c, mut d, t) = (
        Console {
            open: true,
            ..Console::default()
        },
        deck(),
        Instant::now(),
    );
    let mut msg = inventory(&mut c, &mut d, t);
    msg["terminals"] = json!([msg["terminals"][0], msg["terminals"][0]]);
    assert!(c.receive(&d, &msg, t));
    assert!(!c.ready());
}

#[test]
fn lines_are_single_use_and_never_replayed_after_loss() {
    let (mut c, mut d, t) = connected();
    for input in ["", "hello\nworld", "test\r", "a\x1b", "foo\u{202e}bar"] {
        *c.line = input.to_owned();
        assert!(c.submit(&d, t).is_none());
    }
    *c.line = "one Δ".into();
    let cmd = c.submit(&d, t).unwrap();
    assert_eq!(cmd["data"], "one Δ\r");
    assert_eq!(cmd["terminal_id"], "A");
    assert_eq!(cmd["chat_id"], "alpha");
    assert_eq!(cmd["expected_pid"], 23);
    assert_eq!(cmd["expected_revision"], 3);
    assert!(c.line.is_empty() && c.writing());
    assert!(c.submit(&d, t).is_none());
    assert!(
        c.update(&mut d, true, t + Duration::from_secs(20))
            .is_none()
    );
    assert_eq!(c.note, UNKNOWN);
    c.refresh();
    assert_eq!(c.update(&mut d, true, t).unwrap()["type"], "execution:get");
    assert!(!c.receive(&d, &cmd, t));
}

#[test]
fn selecting_another_session_drops_old_output_and_prevents_control_reuse() {
    let (mut c, mut d, t) = connected();
    let read = c.update(&mut d, true, t).unwrap();
    assert_eq!(read["type"], "terminal:read");
    *c.line = "drop on switch".into();
    c.output.text = "previous".into();
    c.review_stop(t);
    let key = c.rows[1].key.clone();
    c.select(&key);
    assert!(c.stop(&d, t).is_none());
    assert!(c.output.text.is_empty() && c.line.is_empty());
    assert!(!c.receive(&d, &read, t));
    assert_eq!(c.selected().unwrap().label, "test");
    assert_eq!(c.update(&mut d, true, t).unwrap()["type"], "process:logs");
    assert!(c.submit(&d, t).is_none());
    c.review_stop(t);
    let stop = c.stop(&d, t).unwrap();
    assert_eq!(stop["type"], "process:stop");
    assert_eq!(stop["expected_pid"], 23);
    assert_eq!(stop["expected_revision"], 3);
    assert_eq!(stop["process_id"], "P");
    assert!(c.stop(&d, t).is_none());
    d.active = "beta".into();
    let next = c.update(&mut d, true, t).unwrap();
    assert_eq!(next["type"], "execution:get");
    assert_eq!(next["chat_id"], "beta");
    assert_eq!(d.chats["alpha"].notice, UNKNOWN);
    assert!(c.rows.is_empty());
}

#[test]
fn explicit_open_uses_the_bound_workspace_and_reports_pipe_fallback() {
    let (mut c, d, t) = connected();
    let open = c.start(&d, t).unwrap();
    assert_eq!(open["type"], "terminal:open");
    assert_eq!(open["chat_id"], "alpha");
    assert!(open.get("cwd").is_none() && open.get("argv").is_none());
    assert!(c.start(&d, t).is_none());
    let mut record = record(Kind::Terminal, "alpha", "B");
    record["transport"] = "pipe_fallback".into();
    record["capabilities"]["true_pty"] = false.into();
    record["chat_id"] = "alpha".into();
    let msg = json!({"type":"terminal:accepted","operation":"open","chat_id":"alpha",
        "schema":"variant1.execution-command.v1","request_id":open["request_id"],"result":record});
    assert!(c.receive(&d, &msg, t));
    assert_eq!(c.selected().unwrap().mode, Mode::Pipes);
    assert!(!c.receive(&d, &msg, t));
    *c.line = "test".into();
    let request = c.submit(&d, t).unwrap();
    assert_eq!(request["data"], "test\n");
    assert_eq!(request["terminal_id"], "B");
    assert!(c.failed(&request));
    assert!(!c.ready() && !c.writing());
}

#[test]
fn stop_confirmation_expires_and_never_moves_to_another_pid_or_revision() {
    for case in 0..6 {
        let (mut c, mut d, t) = connected();
        c.review_stop(t);
        let mut now = t;
        match case {
            0 => c.rows[0].pid = Some(24),
            1 => c.rows[0].revision += 1,
            2 => d.epoch += 1,
            3 => now += Duration::from_secs(31),
            4 => c.cancel(),
            _ => (),
        }
        let command = c.stop(&d, now);
        if case == 5 {
            let command = command.unwrap();
            assert_eq!(command["type"], "terminal:close");
            assert_eq!(command["expected_pid"], 23);
            assert_eq!(command["expected_revision"], 3);
            assert_eq!(command["terminal_id"], "A");
        } else {
            assert!(command.is_none());
        }
        assert!(c.stop(&d, now).is_none());
    }
}

#[test]
fn interrupt_binds_the_selected_process_and_does_not_repeat() {
    for (index, kind) in [(0, "terminal"), (1, "process")] {
        let (mut c, d, t) = connected();
        let key = c.rows[index].key.clone();
        c.select(&key);
        let command = c.interrupt(&d, t).unwrap();
        assert_eq!(command["type"], format!("{kind}:signal"));
        assert_eq!(command["name"], "interrupt");
        assert_eq!(command[format!("{kind}_id")], key.id);
        assert_eq!(command["expected_revision"], 3);
        assert_eq!(command["expected_pid"], 23);
        assert!(c.interrupt(&d, t).is_none());
        let msg = json!({"type":format!("{kind}:rejected"),"chat_id":"alpha",
            "operation":"signal","schema":"variant1.execution-command.v1","request_id":command["request_id"],"error":"private details"});
        assert!(c.receive(&d, &msg, t));
        assert!(!c.note.contains("private") && !c.ready());
        assert!(c.interrupt(&d, t).is_none());
    }
}

#[test]
fn missing_identity_never_permits_an_effect() {
    for missing_pid in [true, false] {
        let (mut c, d, t) = connected();
        if missing_pid {
            c.rows[0].pid = None;
        } else {
            c.rows[0].revision = 0;
        }
        *c.line = "staged".into();
        assert!(c.submit(&d, t).is_none());
        assert!(c.interrupt(&d, t).is_none());
        c.review_stop(t);
        assert!(!c.confirming());
        assert!(c.stop(&d, t).is_none());
    }
}

#[test]
fn refreshed_identity_discards_input_and_stale_inventory_is_rejected() {
    let (mut c, mut d, t) = connected();
    *c.line = "previous process".into();
    c.review_stop(t);
    let mut msg = inventory(&mut c, &mut d, t + IDLE);
    msg["terminals"][0]["pid"] = 42.into();
    msg["terminals"][0]["revision"] = 4.into();
    assert!(c.receive(&d, &msg, t + IDLE));
    assert!(c.ready() && !c.confirming() && c.line.is_empty());
    assert_eq!(c.selected().unwrap().pid, Some(42));
    let later = t + IDLE + IDLE;
    let stale = inventory(&mut c, &mut d, later);
    assert!(c.receive(&d, &stale, later));
    assert!(!c.ready());
    assert!(c.interrupt(&d, later).is_none());
}

#[test]
fn unsupported_hosts_allow_reads_only_and_drop_pending_controls() {
    for flag in [
        None,
        Some(json!(false)),
        Some(json!("true")),
        Some(json!(1)),
    ] {
        let (mut c, mut d, t) = connected();
        *c.line = "pending".into();
        c.review_stop(t);
        let mut msg = inventory(&mut c, &mut d, t + IDLE);
        msg.as_object_mut().unwrap().remove("guarded_controls");
        if let Some(value) = flag {
            msg["guarded_controls"] = value;
        }
        assert!(c.receive(&d, &msg, t + IDLE));
        assert!(c.ready() && !c.controls() && c.line.is_empty() && !c.confirming());
        assert_eq!(
            c.update(&mut d, true, t + IDLE).unwrap()["type"],
            "terminal:read"
        );
        *c.line = "refuse".into();
        assert!(c.submit(&d, t).is_none());
        assert!(c.start(&d, t).is_none());
        assert!(c.interrupt(&d, t).is_none());
        c.review_stop(t);
        assert!(!c.confirming() && c.stop(&d, t).is_none());
    }
}

#[test]
fn guarded_write_and_signal_must_advance_the_exact_selected_process() {
    for action in ["write", "signal"] {
        for (pid, revision) in [(23, 3), (24, 4), (23, 4)] {
            let (mut c, d, t) = connected();
            *c.line = "once".into();
            let command = if action == "write" {
                c.submit(&d, t)
            } else {
                c.interrupt(&d, t)
            }
            .unwrap();
            let mut result = record(Kind::Terminal, "alpha", "A");
            result["chat_id"] = "alpha".into();
            result["revision"] = revision.into();
            result["pid"] = pid.into();
            let msg = json!({"type":"terminal:accepted","operation":action,"schema":"variant1.execution-command.v1","request_id":command["request_id"],"chat_id":"alpha","result":result});
            assert!(c.receive(&d, &msg, t));
            if pid == 23 && revision == 4 {
                let next = c.interrupt(&d, t).unwrap();
                assert_eq!(next["expected_revision"], 4);
                assert_eq!(next["expected_pid"], 23);
            } else {
                assert!(!c.ready() && c.note == UNKNOWN);
                assert!(c.interrupt(&d, t).is_none());
            }
        }
    }
}
