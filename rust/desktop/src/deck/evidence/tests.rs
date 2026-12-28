use super::*;
use crate::deck::Chat;

fn session() -> Value {
    json!({"type":"chat:session","session":{
        "id":"a","branch_id":"main","project_revision":4,
        "messages":[{"role":"user","text":"Sample","ticket_id":"prompt"},
                    {"role":"assistant","text":"Answer","run_id":"first","node_id":"n1","run_chat_id":"a"},
                    {"role":"assistant","text":"Answer","run_id":"second","node_id":"n2"},
                    {"role":"assistant","text":"Answer","run_id":"foreign","node_id":"n3","run_chat_id":"b"}]
    }})
}

pub(crate) fn current() -> Deck {
    let mut d = Deck::default();
    d.online(1);
    d.recovery.native = true;
    d.turn_changes = true;
    d.active = "a".into();
    d.ingest(session());
    assert!(d.evidence_view().is_some());
    d
}

pub(crate) fn reply(request: &Value) -> Value {
    json!({"type":"chat:changes","ok":true,"session_id":"a","branch_id":"main","project_revision":4,
        "request_id":request["request_id"],"run_id":request["run_id"],"truncated":false,
        "items":[
        {"id":"1".repeat(64),"kind":"cell","status":"ok","label":"Python","execution_count":2,
            "sequence":3,"generation":1,"artifact_ref":format!("artifact://sha256/{}","a".repeat(64)),
            "verification":"current","result_preview":"Order    Count    Amount\nA17      2        48"},
        {"id":"2".repeat(64),"kind":"patch","status":"ok","label":"Patch","action":"update",
            "path":"analysis/report.csv","verification":"changed"},
        {"id":"3".repeat(64),"kind":"check","status":"ok","label":"Check","exit_code":0,"verification":"earlier"},
        {"id":"4".repeat(64),"kind":"tool","status":"pending","label":"Store"},
        {"id":"5".repeat(64),"kind":"tool","status":"unknown_effect","label":"Publish"}]})
}

fn open(d: &mut Deck, run: &str) -> Value {
    d.evidence_action(Intent::Read(run.into()), Instant::now())
        .unwrap()
}

fn pin(d: &mut Deck, run: &str, key: &str) {
    assert!(
        d.evidence_action(
            Intent::Pin {
                run: run.into(),
                id: key.repeat(64)
            },
            Instant::now()
        )
        .is_none()
    );
}

fn ready(d: &Deck) -> &Report {
    let State::Ready(report) = &d.evidence.panel.as_ref().unwrap().state else {
        panic!()
    };
    report
}

#[test]
fn review_requires_a_current_run_item_and_matching_listed_project() {
    let mut d = current();
    let mut update = session();
    update["session"]["project"] = json!({"root":"/fixture"});
    d.ingest(update.clone());
    let request = open(&mut d, "first");
    d.ingest(reply(&request));
    let id = "2".repeat(64);
    assert!(d.review_target("first", &id).is_none());
    let row = crate::deck::Summary::from_list(&update["session"]);
    d.sessions = vec![row.clone()];
    let target = d.review_target("first", &id).unwrap();
    assert_eq!(target.path, "analysis/report.csv");
    assert!(d.review_target("second", &id).is_none());
    assert!(d.review_target("first", &"1".repeat(64)).is_none());
    d.sessions.push(row);
    assert!(d.review_target("first", &id).is_none());
    d.sessions.pop();
    d.sessions[0].project_revision = Some(5);
    assert!(d.review_target("first", &id).is_none());
    d.sessions[0].project_revision = Some(4);
    d.sessions[0].root = "/other".into();
    assert!(d.review_target("first", &id).is_none());
    d.sessions[0].root = "/fixture".into();
    for verification in ["earlier", "unverified"] {
        let mut report = reply(&open(&mut d, "first"));
        report["items"][1]["verification"] = json!(verification);
        d.ingest(report);
        assert!(d.review_target("first", &id).is_none());
    }
    update["session"]["project_revision"] = json!(5);
    d.ingest(update);
    assert!(target.lifetime.upgrade().is_none());
}

#[test]
fn changes_only_read_displayed_runs_and_reject_mismatched_replies() {
    let mut d = current();
    assert!(d.evidence.panel.is_none());
    let now = Instant::now();
    for run in ["", "prompt", "foreign", "unknown", "first\n"] {
        assert!(d.evidence_action(Intent::Read(run.into()), now).is_none());
    }
    let old = open(&mut d, "first");
    let cmd = open(&mut d, "second");
    assert!(pinned_read("a", &cmd));
    assert!(!pinned_read("b", &cmd));
    for (field, value) in [
        ("extra", json!(true)),
        ("run_id", json!("\t")),
        ("request_id", json!("x/y")),
    ] {
        let mut tampered = cmd.clone();
        tampered[field] = value;
        assert!(!pinned_read("a", &tampered));
    }
    assert!(d.ingest(reply(&old)).is_empty());
    for field in ["session_id", "run_id", "request_id"] {
        let mut bad = reply(&cmd);
        bad[field] = json!("other");
        assert!(d.ingest(bad).is_empty() && d.evidence.waiting());
    }
    assert!(d.ingest(reply(&cmd)).is_empty());
    let rows = &ready(&d).items;
    assert_eq!(rows[0].label, "Publish");
    assert_eq!(rows[1].label, "Store");
    assert_eq!(rows[4].label, "Python");
    d.failed_send(&cmd);
    assert_eq!(ready(&d).items.len(), 5);
    d.evidence_action(Intent::Close, now);
    assert!(d.ingest(reply(&cmd)).is_empty());
    assert!(d.evidence.panel.is_none());
}

#[test]
fn changes_fail_closed_on_invalid_or_timed_out_reads_without_retry() {
    let mut d = current();
    for (ptr, value) in [
        ("/branch_id", json!("other")),
        ("/project_revision", json!(5)),
        ("/ok", json!(false)),
        ("/items/0/label", json!("a\nb")),
        ("/items/1/path", json!("../private")),
        ("/items/0/artifact_ref", json!("file:///tmp/unsafe")),
        ("/items/2/status", json!("success")),
        ("/items/0/id", json!("2".repeat(64))),
        ("/items/0/result_preview", json!("x".repeat(801))),
        ("/items/4/kind", json!("payment")),
        ("/items", json!([{}])),
    ] {
        let mut bad = reply(&open(&mut d, "first"));
        *bad.pointer_mut(ptr).unwrap() = value;
        assert!(d.ingest(bad).is_empty());
        assert!(
            matches!(d.evidence.panel.as_ref().unwrap().state, State::Unavailable),
            "{ptr}"
        );
    }
    let cmd = open(&mut d, "first");
    d.evidence.expire(Instant::now() + TIMEOUT);
    assert!(d.ingest(reply(&cmd)).is_empty());
    assert!(matches!(
        d.evidence.panel.as_ref().unwrap().state,
        State::Unavailable
    ));
    let cmd = open(&mut d, "first");
    d.failed_send(&cmd);
    assert!(!d.evidence.waiting());
    assert!(d.notice.is_empty());
}

#[test]
fn pins_are_bounded_and_never_silently_follow_other_runs_or_branches() {
    let mut d = current();
    for run in ["first", "second"] {
        let response = reply(&open(&mut d, run));
        d.ingest(response);
        pin(&mut d, run, "1");
        pin(&mut d, run, "1");
    }
    pin(&mut d, "second", "2");
    assert_eq!(d.evidence.pins.len(), 2);
    let mut changed = reply(&open(&mut d, "first"));
    changed["items"][0]["verification"] = json!("missing");
    d.ingest(changed);
    assert!(d.evidence.pins[0].outdated && !d.evidence.pins[1].outdated);
    assert!(d.evidence.pins[0].item.verification == Some(Verification::Current));
    let _ = open(&mut d, "second");
    d.evidence.expire(Instant::now() + TIMEOUT);
    assert!(d.evidence.pins[1].outdated);
    let healthy = reply(&open(&mut d, "second"));
    d.ingest(healthy);
    assert!(!d.evidence.pins[1].outdated);
    d.evidence_action(Intent::Remove(1), Instant::now());
    d.ingest(session());
    assert_eq!(d.evidence.pins.len(), 1);
    let cmd = open(&mut d, "second");
    let mut switched = session();
    switched["session"]["branch_id"] = json!("other");
    d.ingest(switched);
    d.ingest(reply(&cmd));
    assert!(d.evidence.pins.is_empty() && d.evidence.panel.is_none());
    d.offline();
    assert!(d.evidence_view().is_none() && !d.turn_changes);
}

#[test]
fn steered_runs_can_share_an_id_but_never_cross_owners() {
    let mut d = current();
    let mut value = session();
    value["session"]["messages"][2]["run_id"] = json!("first");
    d.ingest(value);
    let mut response = reply(&open(&mut d, "first"));
    let patch = &mut response["items"][1];
    patch.as_object_mut().unwrap().remove("path");
    patch["verification"] = json!("earlier");
    d.ingest(response);
    assert!(
        ready(&d)
            .items
            .iter()
            .any(|p| p.kind == Kind::Patch && p.path.is_none())
    );
    d.chats.insert("b".into(), Chat::default());
    d.active = "b".into();
    assert!(d.evidence_view().is_none());
    d.active = "a".into();
    d.turn_changes = false;
    d.ingest(session());
    assert!(d.evidence_view().is_none());
}

#[test]
fn earlier_answers_require_the_visible_page_and_keep_the_latest_draft() {
    use crate::deck::history::Action as History;
    let mut d = current();
    let mut latest = session();
    latest["session"]["messages"] = json!([
        {"role":"assistant","node_id":"n9","ts":2.0,"run_id":"second","text":"Answer"}]);
    latest["history_page"] = json!({"schema":"variant1.history-page.v1","start":1,"end":2,
        "total":2,"has_before":true,"before":"a".repeat(48)});
    d.ingest(latest.clone());
    d.chats.get_mut("a").unwrap().draft = "Keep".into();
    let now = Instant::now();
    let old = open(&mut d, "second");
    let previous = d.history_action(History::Earlier, now).unwrap();
    let page = json!({"type":"chat:history:page","session_id":"a","ok":true,
        "request_id":previous["request_id"],"before":previous["before"],
        "history_page":{"schema":"variant1.history-page.v1","start":0,"end":1,"total":2,
            "has_before":false,"before":null},"messages":[
            {"role":"assistant","node_id":"n1","run_chat_id":"a","ts":1.0,"run_id":"first","text":"Answer"}]});
    d.ingest(page);
    assert!(d.earlier_lines().is_some());
    d.ingest(reply(&old));
    assert!(!d.evidence.waiting());
    assert!(
        d.evidence_action(Intent::Read("second".into()), now)
            .is_none()
    );
    let current = open(&mut d, "first");
    assert!(d.ingest(reply(&current)).is_empty());
    pin(&mut d, "first", "1");
    assert_eq!(d.evidence.pins.len(), 1);
    d.history_action(History::Latest, now);
    d.ingest(latest);
    assert!(
        d.evidence_action(Intent::Read("first".into()), now)
            .is_none()
    );
    assert_eq!(d.evidence.pins[0].run, "first");
    assert_eq!(d.current().unwrap().draft, "Keep");
}

#[test]
fn just_finished_turn_is_readable_without_reopening_or_replaying_it() {
    let mut d = current();
    d.chats.get_mut("a").unwrap().draft = "Print a table".into();
    let ticket = d.submit().unwrap()["ticket_id"].clone();
    d.ingest(json!({"type":"start","session_id":"a","ticket_id":ticket,"run_id":"new","admission_id":"m"}));
    assert!(
        d.evidence_action(Intent::Read("new".into()), Instant::now())
            .is_none()
    );
    let commands = d.ingest(
        json!({"type":"done","session_id":"a","ticket_id":ticket,"run_id":"new",
        "admission_id":"m","status":"ok","durable":true,"text":"Here is the table."}),
    );
    assert!(
        commands
            .iter()
            .all(|c| c["type"] != "chat:changes:get" && c["type"] != "chat")
    );
    let cmd = open(&mut d, "new");
    let mut empty = reply(&cmd);
    empty["items"] = json!([]);
    assert!(d.ingest(empty).is_empty());
    assert!(ready(&d).items.is_empty());
    assert!(d.current().unwrap().pending.is_none());
}
