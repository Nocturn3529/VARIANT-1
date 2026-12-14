use super::fixture::*;
use super::*;

fn inventory() -> Value {
    json!({"hub_review":capability(),"supported_actions":["search","files","download","cancel"],"jobs":[]})
}

fn ready() -> Panel {
    let mut p = Panel::parse(&inventory()).unwrap();
    p.navigate(Page::Search);
    p.query = "  Granite ".into();
    p
}

fn review(p: &mut Panel, op: Operation, now: Instant) -> Value {
    let request = p.propose(op, now).unwrap();
    assert!(p.busy() && p.propose(op, now).is_none() && p.decide(true, now).is_none());
    let ack = reply(&request);
    p.receive(&ack, now);
    assert!(p.reviewing().is_some());
    assert!(p.propose(op, now).is_none());
    let confirm = p.decide(true, now).unwrap();
    assert_eq!(confirm["type"], "local-models:confirm");
    assert_eq!(confirm["action"], request["action"]);
    assert_eq!(confirm["review_id"], ack["result"]["review_id"]);
    assert_ne!(confirm["request_id"], request["request_id"]);
    assert!(p.decide(true, now).is_none());
    confirm
}

fn approve(p: &mut Panel, op: Operation, now: Instant) -> Value {
    let confirm = review(p, op, now);
    p.receive(&reply(&confirm), now);
    assert!(!p.busy());
    confirm
}

fn selected(now: Instant) -> Panel {
    let mut p = ready();
    approve(&mut p, Operation::Search, now);
    approve(&mut p, Operation::Files(0), now);
    assert!(p.propose(Operation::Download, now).is_none());
    let c = p.catalog.as_mut().unwrap();
    c.model = Some(0);
    c.projector = Some(1);
    p
}

#[test]
fn requires_inventory_on_the_exact_origin_and_matching_key_revision() {
    let mut data = inventory();
    for (path, bad) in [
        ("/hub_review/origin", json!("https://huggingface.co/")),
        ("/hub_review/schema", json!("variant1.hub.v2")),
        ("/hub_review/saved_key_available", json!(false)),
        ("/hub_review/credential_revision", json!("D".repeat(64))),
        ("/supported_actions", json!(["files", "download"])),
        ("/jobs", json!(null)),
    ] {
        let mut d = data.clone();
        *d.pointer_mut(path).unwrap() = bad;
        assert!(Panel::parse(&d).is_none());
    }
    data["hub_review"]["saved_key_available"] = false.into();
    data["hub_review"]["credential_revision"] = "".into();
    let mut p = Panel::parse(&data).unwrap();
    assert!(!p.key_available());
    p.navigate(Page::Search);
    p.query = "m".into();
    p.use_key = true;
    assert!(p.propose(Operation::Search, Instant::now()).is_none());
}

#[test]
fn credential_consent_is_optional_and_scoped_to_one_request() {
    let now = Instant::now();
    let mut p = ready();
    let msg = approve(&mut p, Operation::Search, now);
    assert_eq!(
        msg["action"],
        json!({"operation":"search","origin":ORIGIN,"query":"Granite","limit":20,"credential":"anonymous","credential_revision":""})
    );
    p.use_key = true;
    let msg = approve(&mut p, Operation::Files(0), now);
    assert_eq!(
        msg["action"],
        json!({"operation":"files","origin":ORIGIN,"repo":REPO,"revision":"main","credential":"saved","credential_revision":"e".repeat(64)})
    );
    assert!(!p.use_key);
    let c = p.catalog.as_mut().unwrap();
    c.model = Some(0);
    assert_eq!(c.selected().unwrap().paths(), [PART1, PART2]);
    c.projector = Some(1);
    let msg = approve(&mut p, Operation::Download, now);
    assert_eq!(
        msg["action"],
        json!({"operation":"download","origin":ORIGIN,"repo":REPO,"revision":"a".repeat(40),"paths":[PART1,PART2,VISION],"catalog_id":"b".repeat(64),"credential":"anonymous","credential_revision":""})
    );
    assert!(p.page == Page::Downloads && p.catalog.is_none());
    assert_eq!(p.jobs.len(), 1);
    let cancel = approve(&mut p, Operation::Cancel(0), now);
    assert_eq!(
        cancel["action"],
        json!({"operation":"cancel","job_id":p.jobs[0].id})
    );
    assert!(p.blocked && p.propose(Operation::Cancel(0), now).is_none());
}

#[test]
fn decline_or_leave_clears_key_and_never_promotes_an_old_proof() {
    let now = Instant::now();
    let mut p = ready();
    p.use_key = true;
    let req = p.propose(Operation::Search, now).unwrap();
    let ack = reply(&req);
    let mut late = ack.clone();
    late["request_id"] = "elsewhere".into();
    p.receive(&late, now);
    assert!(p.busy() && p.reviewing().is_none());
    p.receive(&ack, now);
    let decline = p.decide(false, now).unwrap();
    assert_eq!(decline["approved"], false);
    assert_eq!(decline["action"], req["action"]);
    p.receive(&reply(&decline), now);
    p.receive(&ack, now);
    assert!(!p.use_key && p.results.is_none() && !p.blocked);
    assert!(p.decide(true, now).is_none());
    p.use_key = true;
    p.navigate(Page::Installed);
    assert!(!p.use_key && p.propose(Operation::Search, now).is_none());
}

#[test]
fn stale_or_altered_proof_never_enables_approval() {
    let now = Instant::now();
    for (path, bad) in [
        ("/operation", json!("confirm")),
        ("/result/review_id", json!("a")),
        ("/result/remaining_ms", json!(120001)),
        ("/result/remaining_ms", json!(0)),
        ("/result/action/credential", json!("saved")),
        ("/result/action/limit", json!(21)),
        ("/result/manifest", json!({})),
    ] {
        let mut p = ready();
        let mut frame = reply(&p.propose(Operation::Search, now).unwrap());
        *frame.pointer_mut(path).unwrap() = bad;
        p.receive(&frame, now);
        assert!(p.blocked && p.decide(true, now).is_none());
    }
    let mut p = ready();
    let frame = reply(&p.propose(Operation::Search, now).unwrap());
    p.receive(&frame, now);
    assert!(p.decide(true, now + Duration::from_secs(120)).is_none());
    assert!(p.blocked);
    let mut p = selected(now);
    let frame = reply(
        &p.propose(Operation::Download, now + Duration::from_secs(299))
            .unwrap(),
    );
    p.receive(&frame, now + Duration::from_secs(299));
    assert!(p.decide(true, now + Duration::from_secs(300)).is_none());
    assert!(p.blocked && p.catalog.is_none());
}

#[test]
fn rejects_untrusted_labels_and_incomplete_file_groups() {
    let now = Instant::now();
    for text in [
        "".to_owned(),
        "a".repeat(201),
        "a\u{202e}b".into(),
        "a\nb".into(),
    ] {
        let mut p = ready();
        p.query = text;
        assert!(p.propose(Operation::Search, now).is_none());
    }
    let mut results = search();
    results["items"][0]["repo"] = "owner/../name".into();
    assert!(catalog::search(&results).is_none());
    for (path, bad) in [
        ("/repo", json!("other/model")),
        ("/catalog_id", json!("f".repeat(63))),
        ("/revision", json!("main")),
        ("/files/0/path", json!(PART2)),
        ("/files/1/projector", json!(true)),
        ("/files/0/bytes", json!(u64::MAX)),
        ("/files/0/sha256", json!("A".repeat(64))),
        ("/variants/0/bytes", json!(1)),
        ("/variants/0/paths/0", json!(PART2)),
        ("/variants/0/label", json!("x\u{202e}")),
    ] {
        let mut list = listing();
        *list.pointer_mut(path).unwrap() = bad;
        assert!(Catalog::parse(&list, REPO, now).is_none(), "{path}");
    }
    let mut list = listing();
    list["variants"][0]["paths"] = json!([PART2, PART1]);
    let mut c = Catalog::parse(&list, REPO, now).unwrap();
    c.model = Some(0);
    assert!(c.selected().is_none());
    c.model = Some(1);
    assert!(c.selected().is_none());
}

#[test]
fn manifest_must_identify_every_part_and_exact_byte_total() {
    let now = Instant::now();
    for (path, bad) in [
        ("/total_bytes", json!(1)),
        ("/files/0/sha256", json!("")),
        ("/files/2/projector", json!(false)),
        ("/files/2/path", json!("../evil.gguf")),
        ("/files/1/bytes", json!(99)),
        ("/files/1", listing()["files"][0].clone()),
        ("/files", json!([])),
    ] {
        let mut p = selected(now);
        let mut ack = reply(&p.propose(Operation::Download, now).unwrap());
        *ack["result"]["manifest"].pointer_mut(path).unwrap() = bad;
        p.receive(&ack, now);
        assert!(p.blocked && p.catalog.is_none() && p.decide(true, now).is_none());
    }
}

#[test]
fn mismatched_job_or_lost_confirmation_requires_inventory_refresh() {
    let now = Instant::now();
    for (path, bad) in [
        ("/review_id", json!("2".repeat(64))),
        ("/operation", json!("files")),
        ("/output/request_id", json!("old")),
        ("/output/status", json!("done")),
        ("/output/paths", json!([PART1])),
        ("/output/total_bytes", json!(11)),
        ("/output/revision", json!("4".repeat(40))),
        ("/approved", json!(false)),
    ] {
        let mut p = selected(now);
        let mut ack = reply(&review(&mut p, Operation::Download, now));
        *ack["result"].pointer_mut(path).unwrap() = bad;
        p.receive(&ack, now);
        assert!(p.blocked && p.jobs.is_empty() && p.catalog.is_none());
    }
    let mut p = selected(now);
    let ack = reply(&review(&mut p, Operation::Download, now));
    p.receive(&ack, now + Duration::from_secs(45));
    assert!(p.blocked && p.jobs.is_empty() && p.propose(Operation::Download, now).is_none());
}

#[test]
fn only_unique_running_jobs_allow_cancellation() {
    let mut data = inventory();
    let row = job(&json!("old"));
    data["jobs"] = json!([row, row]);
    assert!(Panel::parse(&data).is_none());
    data["jobs"] = json!([row]);
    data["jobs"][0]["id"] = "download_1".into();
    assert!(Panel::parse(&data).is_none());
    data["jobs"] = json!([row]);
    data["jobs"][0]["status"] = "interrupted".into();
    let mut p = Panel::parse(&data).unwrap();
    p.navigate(Page::Downloads);
    assert!(p.propose(Operation::Cancel(0), Instant::now()).is_none());
}
