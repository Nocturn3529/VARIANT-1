use super::*;

fn ready() -> Deck {
    let mut deck = Deck::default();
    deck.online(4);
    deck.recovery.native = true;
    deck.active = "viewer".into();
    let chat = deck.chats.entry("viewer".into()).or_default();
    chat.loaded = true;
    chat.draft = "Keep this draft".into();
    deck
}

fn roster(req: &Value) -> Value {
    let root = json!({"child_id":"alpha","child_chat_id":"childchat_root","parent_chat_id":"viewer","parent_child_id":null,
        "name":"Plan","task":"Review the rollout","run_generation":1,"run_id":null,"status":"completed",
        "outcome":{"status":"completed","independently_verified":false},"cleanup":null});
    let mut leaf = root.clone();
    for (k, v) in [
        ("parent_chat_id", "childchat_root"),
        ("parent_child_id", "alpha"),
        ("child_id", "beta"),
        ("child_chat_id", "childchat_leaf"),
        ("name", "Check"),
        ("status", "running"),
        ("run_id", "run-b"),
    ] {
        leaf[k] = v.into();
    }
    leaf["outcome"]["status"] = "blocked".into();
    leaf["run_generation"] = 2.into();
    json!({"type":"children:snapshot","schema":"variant1.children-snapshot.v1","request_id":req["request_id"],"session_id":"viewer",
       "revision":6,"total":2,"active":1,"blocked":1,"truncated":false,"children":[root,leaf]})
}
fn open() -> (Deck, Value) {
    let mut deck = ready();
    let cmd = deck.read_agents(None).unwrap();
    assert!(pinned_read("viewer", &cmd));
    let snapshot = roster(&cmd);
    assert!(deck.ingest(snapshot.clone()).is_empty());
    (deck, snapshot)
}

#[test]
fn run_intervals_require_a_known_start_and_an_observed_end() {
    let mut item = json!({"status":"completed","started_at":1.250,"completed_at":2.025});
    assert_eq!(rows::interval(&item, 3000), Some((1250, 2025)));
    assert_eq!(rows::interval(&item, 2000), None);
    item["completed_at"] = 1.into();
    assert_eq!(rows::interval(&item, 3000), None);
    item["completed_at"] = Value::Null;
    assert_eq!(rows::interval(&item, 3000), None);
    item["status"] = "running".into();
    assert_eq!(rows::interval(&item, 3000), Some((1250, 3000)));
    item["cleanup"] = json!({"status":"retiring"});
    assert_eq!(rows::interval(&item, 3000), None);
}

fn direct_detail() -> (Deck, Value) {
    let mut deck = ready();
    let cmd = deck.read_agents(None).unwrap();
    let mut snapshot = roster(&cmd);
    let child = &mut snapshot["children"][1];
    child["parent_chat_id"] = "viewer".into();
    child["parent_child_id"] = Value::Null;
    child["run_id"] = json!("a".repeat(48));
    assert!(deck.ingest(snapshot.clone()).is_empty());
    let mut msg = detail(&mut deck, &snapshot);
    msg["native_receipts"] = json!({
        "schema":"variant1.child-receipts.v1","parent_chat_id":"viewer",
        "child_chat_id":"childchat_leaf","child_id":"beta","run_generation":2,"run_id":"a".repeat(48),
        "truncated":false,"items":[
            {"receipt_id":"b".repeat(64),"kind":"read_file","status":"pending"},
            {"receipt_id":"c".repeat(64),"kind":"other","status":"ok"},
            {"receipt_id":"d".repeat(64),"kind":"session","status":"failed"},
            {"receipt_id":"e".repeat(64),"kind":"glob","status":"unknown_effect"}
        ]
    });
    (deck, msg)
}

#[test]
fn native_receipts_have_their_own_scope_order_and_lifetime() {
    let (mut deck, msg) = direct_detail();
    assert!(deck.ingest(msg).is_empty());
    let detail = deck.agents.state().unwrap().detail.as_ref().unwrap();
    assert!(detail.more_activity && detail.activity.len() == 1);
    let receipts = detail.receipts.as_ref().unwrap();
    assert!(!receipts.truncated);
    assert_eq!(
        receipts
            .rows
            .iter()
            .map(|r| (r.kind.as_str(), r.status))
            .collect::<Vec<_>>(),
        [
            ("read_file", "Pending"),
            ("other", "Succeeded"),
            ("session", "Failed"),
            ("glob", "Effect unknown")
        ]
    );
    assert!(
        deck.ingest(
            json!({"type":"children:changed","schema":"variant1.children-changed.v1",
        "session_id":"viewer","revision":7})
        )
        .is_empty()
    );
    assert!(deck.agents.state().unwrap().detail.is_none());
    assert_eq!(deck.current().unwrap().draft, "Keep this draft");
}

#[test]
fn nested_agent_does_not_inherit_direct_child_receipts() {
    let mut deck = ready();
    let cmd = deck.read_agents(None).unwrap();
    let mut snapshot = roster(&cmd);
    snapshot["children"][1]["run_id"] = json!("a".repeat(48));
    assert!(deck.ingest(snapshot.clone()).is_empty());
    let mut msg = detail(&mut deck, &snapshot);
    msg["native_receipts"] = direct_detail().1["native_receipts"].clone();
    assert!(deck.ingest(msg).is_empty());
    let child = deck.agents.state().unwrap().detail.as_ref().unwrap();
    assert!(child.receipts.is_none());
    assert_eq!(child.activity.len(), 1);
}

#[test]
fn malformed_or_unrelated_receipts_never_replace_the_work_history() {
    for (key, value) in [
        ("/schema", json!("other")),
        ("/parent_chat_id", json!("other")),
        ("/child_chat_id", json!("childchat_root")),
        ("/child_id", json!("alpha")),
        ("/run_generation", json!(3)),
        ("/run_id", json!("b".repeat(48))),
        ("/truncated", json!("true")),
        ("/items/0/receipt_id", json!("c".repeat(64))),
        ("/items/0/receipt_id", json!("A".repeat(64))),
        ("/items/0/kind", json!("untrusted")),
        ("/items/0/status", json!("completed")),
        (
            "/items/0",
            json!({"receipt_id":"f".repeat(64),"status":"ok","kind":"session","input":"private"}),
        ),
        (
            "/items",
            Value::Array(
                (0..51)
                    .map(|n| json!({"receipt_id":format!("{n:064x}"),"kind":"other","status":"ok"}))
                    .collect(),
            ),
        ),
    ] {
        let (mut deck, mut msg) = direct_detail();
        *msg["native_receipts"].pointer_mut(key).unwrap() = value;
        assert!(deck.ingest(msg).is_empty());
        let d = deck.agents.state().unwrap().detail.as_ref().unwrap();
        assert!(d.receipts.is_none(), "{key}");
        assert_eq!(d.activity[0].kind, "read");
    }
}

fn detail(deck: &mut Deck, snapshot: &Value) -> Value {
    let cmd = deck.read_agents(Some(1)).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"children:detail:get","child_id":"beta","request_id":cmd["request_id"],"session_id":"viewer","limit":50})
    );
    assert!(pinned_read("viewer", &cmd));
    let mut child = snapshot["children"][1].clone();
    child["report"] = "  test report Δ  ".into();
    child["report_truncated"] = true.into();
    child["terminal_reason"] = "".into();
    child["error"] = "".into();
    child["outcome"]["summary"] = "Waiting for input".into();
    json!({"type":"children:detail","schema":"variant1.child-detail.v1","session_id":"viewer","revision":6,
         "request_id":cmd["request_id"],"child":child,"activity_revision":81,"activity_provenance":"canonical_work_operations",
         "truncated":true,"activity":[{"operation_id":"one","kind":"read","status":"completed","run_id":"run-b",
         "scope":{"chat_id":"childchat_leaf","run_id":"run-b"},"private":"HIDDEN"}]})
}
#[test]
fn read_is_explicit_scoped_and_not_an_agent_control() {
    let mut deck = ready();
    assert!(deck.agents.state().is_none() && deck.read_agents(Some(0)).is_none());
    let cmd = deck.read_agents(None).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"children:snapshot:get","request_id":cmd["request_id"],"session_id":"viewer","limit":100})
    );
    assert!(deck.read_agents(None).is_none());
    assert!(!pinned_read("other", &cmd));
    let mut extra = cmd.clone();
    extra["confirmed"] = true.into();
    assert!(!pinned_read("viewer", &extra));
    let mut snapshot = roster(&cmd);
    snapshot["session_id"] = "other".into();
    assert!(deck.ingest(snapshot.clone()).is_empty() && deck.agents.waiting());
    snapshot["session_id"] = "viewer".into();
    snapshot["request_id"] = "old".into();
    assert!(deck.ingest(snapshot).is_empty() && deck.agents.waiting());
    let ok = roster(&cmd);
    assert!(deck.ingest(ok.clone()).is_empty());
    let msg = detail(&mut deck, &ok);
    assert!(deck.ingest(msg.clone()).is_empty());
    let state = deck.agents.state().unwrap();
    let d = state.detail.as_ref().unwrap();
    assert!(d.truncated && d.more_activity && d.report == "  test report Δ  ");
    assert_eq!(
        state.snapshot.as_ref().unwrap().rows[d.index].outcome,
        "blocked"
    );
    assert_eq!(d.activity[0].kind, "read");
    deck.agents.back();
    assert!(deck.ingest(msg).is_empty() && deck.agents.state().unwrap().detail.is_none());
    let c = deck.current().unwrap();
    assert!(c.draft == "Keep this draft" && c.pending.is_none() && c.lines.is_empty());
}

#[test]
fn stale_updates_timeouts_and_navigation_retire_pending_reads() {
    let (mut deck, snapshot) = open();
    let pending = detail(&mut deck, &snapshot);
    for revision in [5, 6, 7] {
        assert!(deck.ingest(json!({"type":"children:changed","schema":"variant1.children-changed.v1","revision":revision,"session_id":"viewer"})).is_empty());
        assert_eq!(deck.agents.waiting(), revision <= 6);
    }
    assert!(deck.ingest(pending).is_empty());
    assert!(deck.agents.state().unwrap().snapshot.is_none());
    let request = deck.read_agents(None).unwrap();
    deck.ingest(roster(&request));
    assert!(deck.agents.state().unwrap().snapshot.is_none());
    let request = deck.read_agents(None).unwrap();
    deck.agents.expire(Instant::now() + Duration::from_secs(20));
    assert!(!deck.agents.waiting());
    deck.ingest(roster(&request));
    assert!(deck.agents.state().unwrap().snapshot.is_none());
    let request = deck.read_agents(None).unwrap();
    deck.failed_send(&request);
    assert!(!deck.agents.waiting());
    let request = deck.read_agents(None).unwrap();
    deck.navigate(Some("other")).unwrap();
    deck.ingest(roster(&request));
    assert!(deck.agents.state().is_none());
    deck.offline();
    deck.online(8);
    assert!(deck.read_agents(None).is_none());
}

#[test]
fn details_bind_owner_identity_generation_and_activity_scope() {
    for (path, bad) in [
        ("/child/child_chat_id", json!("childchat_other")),
        ("/child/child_id", json!("alpha")),
        ("/child/parent_chat_id", json!("viewer")),
        ("/child/parent_child_id", json!("else")),
        ("/child/run_generation", json!(3)),
        ("/child/run_id", json!("other")),
        ("/child/cleanup", json!({"status":"deleting"})),
        ("/activity/0/scope/chat_id", json!("viewer")),
        ("/activity/0/scope/run_id", json!("else")),
        ("/activity_revision", json!(-1)),
        ("/revision", json!(5)),
        ("/revision", json!(7)),
        ("/type", json!("children:rejected")),
        ("/child/outcome/independently_verified", json!(true)),
    ] {
        let (mut deck, snapshot) = open();
        let mut msg = detail(&mut deck, &snapshot);
        *msg.pointer_mut(path).unwrap() = bad;
        assert!(deck.ingest(msg).is_empty());
        let state = deck.agents.state().unwrap();
        assert!(state.detail.is_none() && !state.notice.is_empty(), "{path}");
    }
}

#[test]
fn missing_or_ambiguous_parents_and_repeated_activity_are_refused() {
    let req = json!({"request_id":"req"});
    for (key, bad) in [
        ("child_id", "alpha"),
        ("child_chat_id", "childchat_root"),
        ("parent_child_id", "missing"),
        ("parent_chat_id", "other"),
        ("child_chat_id", "wrong"),
    ] {
        let mut msg = roster(&req);
        msg["children"][1][key] = bad.into();
        assert!(Snapshot::parse(&msg, "viewer").is_none(), "{key}");
    }
    let (mut deck, snapshot) = open();
    let mut msg = detail(&mut deck, &snapshot);
    msg["activity"] = json!([msg["activity"][0], msg["activity"][0]]);
    deck.ingest(msg);
    assert!(deck.agents.state().unwrap().detail.is_none());
}

#[test]
fn cleanup_is_visible_without_detail_and_activity_clock_cannot_move_backwards() {
    let mut deck = ready();
    let mut msg = roster(&deck.read_agents(None).unwrap());
    msg["children"][0]["cleanup"] = json!({"status":"pending"});
    deck.ingest(msg.clone());
    assert!(deck.read_agents(Some(0)).is_none());
    let ok = detail(&mut deck, &msg);
    deck.ingest(ok);
    deck.agents.back();
    let mut older = detail(&mut deck, &msg);
    older["activity_revision"] = 80.into();
    deck.ingest(older);
    assert!(deck.agents.state().unwrap().detail.is_none());
}
#[test]
fn truncated_nested_rows_need_the_complete_parent_chain() {
    let mut deck = ready();
    let mut msg = roster(&deck.read_agents(None).unwrap());
    msg["total"] = 103.into();
    msg["truncated"] = true.into();
    let sample = msg["children"][0].clone();
    for i in 2..100 {
        let mut row = sample.clone();
        row["child_id"] = format!("node-{i}").into();
        row["child_chat_id"] = format!("childchat_{i}").into();
        msg["children"].as_array_mut().unwrap().push(row);
    }
    msg["children"][0]["parent_child_id"] = "outside".into();
    msg["children"][0]["parent_chat_id"] = "childchat_outside".into();
    deck.ingest(msg);
    let rows = &deck.agents.state().unwrap().snapshot.as_ref().unwrap().rows;
    assert_eq!(rows.len(), 98);
    assert_eq!(rows[0].id, "node-2");
    assert!(rows.iter().all(|r| r.id != "alpha" && r.id != "beta"));
    assert!(deck.read_agents(Some(98)).is_none());
}
