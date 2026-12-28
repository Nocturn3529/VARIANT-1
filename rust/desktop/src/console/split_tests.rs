use super::*;

fn logs(read: &Value) -> Value {
    json!({"type":"process:accepted","operation":"logs","schema":"variant1.execution-command.v1",
    "request_id":read["request_id"],"chat_id":"alpha",
    "result":{"schema":"variant1.execution-output-page.v1","entity":{"kind":"process","id":"P"},"chat_id":"alpha","after_cursor":0,"end_cursor":3,"next_cursor":3,"more":false,
        "frames":[{"stream":"stdout","start_cursor":0,"end_cursor":3,"bytes":3,"data_base64":"QUJD"}]}})
}

#[test]
fn a_split_reads_distinct_cursors_and_preserves_the_primary_line_and_view() {
    let (mut c, mut d, t) = connected();
    c.output.text = "primary".into();
    *c.line = "unsent".into();
    let process = c.rows[1].key.clone();
    c.watch(&process);
    let read = c.update(&mut d, true, t).unwrap();
    assert_eq!(read["type"], "process:logs");
    assert_eq!(read["process_id"], "P");
    assert!(c.receive(&d, &logs(&read), t));
    assert_eq!(c.watch.as_ref().unwrap().output.text, "ABC");
    assert_eq!(c.output.text, "primary");
    c.swap_watch();
    assert_eq!(c.selected().unwrap().key.id, "A");
    assert_eq!(c.line.as_str(), "unsent");
    assert!(c.note.contains("unsent"));
    let primary = c.update(&mut d, true, t + INTERVAL).unwrap();
    assert_eq!(primary["type"], "terminal:read");
    assert_eq!(primary["after_cursor"], 0);
    c.line.clear();
    c.select(&process);
    assert_eq!(c.selected().unwrap().key.id, "P");
    assert_eq!(c.output.cursor, 3);
    assert_eq!(c.output.text, "ABC");
    assert!(!c.receive(&d, &primary, t + INTERVAL));
    assert_eq!(c.watch.as_ref().unwrap().output.text, "primary");
    c.swap_watch();
    *c.line = "only here".into();
    let send = c.submit(&d, t + INTERVAL).unwrap();
    assert_eq!(send["terminal_id"], "A");
    c.swap_watch();
    assert_eq!(c.selected().unwrap().key.id, "A");
    assert!(c.writing());
}

#[test]
fn closing_or_changing_chat_drops_the_secondary_read_without_stopping_any_process() {
    for close in [true, false] {
        let (mut c, mut d, t) = connected();
        c.watch(&c.rows[1].key.clone());
        let read = c.update(&mut d, true, t).unwrap();
        if close {
            c.end_watch();
            assert_eq!(c.rows.len(), 2);
            assert_eq!(c.update(&mut d, true, t).unwrap()["type"], "terminal:read");
        } else {
            d.active = "beta".into();
            let req = c.update(&mut d, true, t).unwrap();
            assert_eq!(req["type"], "execution:get");
            assert_eq!(req["chat_id"], "beta");
        }
        assert!(c.watch.is_none() && !c.writing());
        assert!(!c.receive(&d, &logs(&read), t));
        assert!(c.output.text.is_empty());
    }
}

#[test]
fn a_new_split_requires_an_explicit_choice_and_a_fresh_same_chat_receipt() {
    for chat in ["alpha", "beta"] {
        let (mut c, d, t) = connected();
        assert!(c.start_beside(&d, t).is_none());
        c.picking_split = true;
        *c.line = "still here".into();
        assert!(c.submit(&d, t).is_none());
        let open = c.start_beside(&d, t).unwrap();
        assert_eq!(open["type"], "terminal:open");
        assert!(c.watch.is_none());
        let mut result = record(Kind::Terminal, chat, "B");
        result["chat_id"] = chat.into();
        let msg = json!({"type":"terminal:accepted","operation":"open","chat_id":chat,
            "schema":"variant1.execution-command.v1","request_id":open["request_id"],"result":result});
        assert!(c.receive(&d, &msg, t));
        if chat == "alpha" {
            assert_eq!(c.watched().unwrap().key.id, "B");
            assert_eq!(c.selected().unwrap().key.id, "A");
            assert_eq!(c.line.as_str(), "still here");
        } else {
            assert!(!c.ready() && c.watch.is_none());
        }
    }
}

#[test]
fn a_changed_pid_or_a_removed_record_cannot_inherit_the_watch() {
    for removed in [false, true] {
        let (mut c, mut d, t) = connected();
        c.watch(&c.rows[1].key.clone());
        let mut snap = inventory(&mut c, &mut d, t + IDLE);
        if removed {
            snap["processes"] = json!([]);
        } else {
            snap["processes"][0]["pid"] = 74.into();
        }
        assert!(c.receive(&d, &snap, t + IDLE));
        assert!(c.ready() && c.watch.is_none());
    }
}
