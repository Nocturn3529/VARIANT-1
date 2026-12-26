use super::*;

pub(crate) fn page() -> Value {
    json!({"type":"inference:platform","local_runtime":{"native_install":true,"supported":true,
        "managed_installed":false,"engine_ready":false,"update_available":false,"custom_active":false,
        "active_binary":"","recommended_backend":"metal","available_backends":["metal","cpu"],"tag":"b10679"},
        "targets":[{"id":TARGET,"runtime_id":RUNTIME,"kind":"managed_binary","installed":false,"tag":"b10679","manageable":true}],
        "install_jobs":[]})
}

pub(crate) fn load(mut value: Value, now: Instant) -> Panel {
    let mut panel = Panel::default();
    assert!(panel.tick(now).is_none());
    let read = panel.refresh(now).unwrap();
    assert_eq!(read["type"], "inference:platform:get");
    value["request_id"] = read["request_id"].clone();
    panel.receive(&value, now);
    panel
}

fn job(name: &str, status: &str) -> Value {
    json!({"type":"inference:install:job","target_id":TARGET,"runtime_id":RUNTIME,"id":name,
        "operation":"install","status":status,"tag":"b10679","backend":"metal",
        "step":"Checking archive","progress":28,"done_bytes":280,"total_bytes":1000})
}

#[test]
fn supported_and_manageable_are_both_required() {
    let now = Instant::now();
    for field in [
        "/local_runtime/native_install",
        "/local_runtime/supported",
        "/targets/0/manageable",
    ] {
        let mut v = page();
        *v.pointer_mut(field).unwrap() = json!(false);
        let mut panel = load(v, now);
        assert!(panel.data.as_ref().unwrap().action().is_none());
        panel.choose(now);
        assert!(panel.confirm(now).is_none());
    }
    for index in 0..8 {
        let mut v = page();
        match index {
            0 => {
                v["local_runtime"]
                    .as_object_mut()
                    .unwrap()
                    .remove("native_install");
            }
            1 => v["targets"][0]["id"] = "other".into(),
            2 => v["targets"][0]["tag"] = "b22".into(),
            3 => v["targets"] = json!([v["targets"][0], v["targets"][0]]),
            4 => v["local_runtime"]["available_backends"] = json!(["other"]),
            5 => v["local_runtime"]["recommended_backend"] = "unlisted".into(),
            6 => v["install_jobs"] = json!([job("a", "running"), job("b", "queued")]),
            _ => v["local_runtime"]["active_binary"] = "../unverified".into(),
        }
        let mut panel = load(v, now);
        panel.choose(now);
        assert!(panel.confirm(now).is_none());
        assert!(panel.cancel("a", now).is_none());
    }
}

#[test]
fn install_update_and_repair_require_one_explicit_confirmation() {
    let now = Instant::now();
    for (installed, update, operation) in [
        (false, false, "install"),
        (true, true, "update"),
        (true, false, "repair"),
        (false, true, "update"),
    ] {
        let mut data = page();
        data["local_runtime"]["managed_installed"] = installed.into();
        data["targets"][0]["installed"] = installed.into();
        data["local_runtime"]["update_available"] = update.into();
        let mut p = load(data, now);
        assert_eq!(p.backend, "metal");
        p.backend = "cpu".into();
        assert!(p.confirm(now).is_none());
        p.choose(now);
        assert!(p.refresh(now).is_none());
        p.back();
        assert!(p.confirm(now).is_none());
        p.choose(now);
        let cmd = p.confirm(now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"inference:install","request_id":cmd["request_id"],
            "runtime_id":"llamacpp","target_id":"managed-binary:llamacpp","operation":operation,"backend":"cpu"})
        );
        assert!(!cmd["request_id"].as_str().unwrap().is_empty());
        assert!(p.confirm(now).is_none());
        assert!(p.tick(now + Duration::from_secs(20)).is_none());
        assert!(p.data.is_none() && p.notice.is_some());
        p.choose(now);
        assert!(p.confirm(now).is_none());
    }
}

#[test]
fn changed_review_expiry_and_lost_replies_never_replay_installation() {
    let now = Instant::now();
    for case in 0..6 {
        let mut panel = load(page(), now);
        panel.choose(now);
        match case {
            0 => panel.backend = "cpu".into(),
            1 => panel.data.as_mut().unwrap().tag = "b10".into(),
            2 => {
                panel.data.as_mut().unwrap().job =
                    Some(Job::parse(&job("other", "queued")).unwrap())
            }
            3 => panel.receive(&page(), now),
            4 => panel.receive(&job("new", "queued"), now),
            _ => assert!(panel.tick(now + Duration::from_secs(60)).is_none()),
        }
        assert!(panel.confirm(now).is_none());
    }
    let mut p = load(page(), now);
    p.choose(now);
    let cmd = p.confirm(now).unwrap();
    assert!(!p.failed(&json!({"request_id":"other"})));
    assert!(p.failed(&cmd));
    let mut late = job("receipt", "queued");
    late["request_id"] = cmd["request_id"].clone();
    p.receive(&late, now);
    assert!(p.data.is_none() && !p.can_cancel());
    assert!(p.tick(now).is_none());
    assert_eq!(p.refresh(now).unwrap()["type"], "inference:platform:get");
}

#[test]
fn only_matching_jobs_can_update_progress_or_be_cancelled() {
    let now = Instant::now();
    let mut p = load(page(), now);
    p.choose(now);
    let cmd = p.confirm(now).unwrap();
    let mut accepted = job("current", "queued");
    accepted["request_id"] = "other".into();
    p.receive(&accepted, now);
    assert!(p.waiting());
    accepted["request_id"] = cmd["request_id"].clone();
    p.receive(&accepted, now);
    assert!(p.can_cancel());
    p.receive(&job("other", "done"), now);
    assert!(p.cancel("other", now).is_none());
    let mut progress = job("current", "running");
    progress["progress"] = 52.into();
    p.receive(&progress, now);
    assert_eq!(p.data.as_ref().unwrap().active().unwrap().progress, 52);
    let cancel = p.cancel("current", now).unwrap();
    assert_ne!(cmd["request_id"], cancel["request_id"]);
    assert_eq!(
        cancel,
        json!({"type":"inference:install:cancel","id":"current","request_id":cancel["request_id"]})
    );
    assert!(p.cancel("current", now).is_none());
    p.receive(&json!({"type":"inference:install:cancelled","request_id":cancel["request_id"],"cancelled":true}),now);
    let refresh = p.tick(now).unwrap();
    assert_eq!(refresh["type"], "inference:platform:get");
    let mut update = page();
    update["request_id"] = refresh["request_id"].clone();
    update["install_jobs"] = json!([progress]);
    p.receive(&update, now);
    assert!(!p.can_cancel());
    p.receive(&job("current", "cancelled"), now);
    let check = p.tick(now).unwrap();
    assert_eq!(check["type"], "inference:platform:get");
    assert_ne!(check["request_id"], refresh["request_id"]);
}

#[test]
fn reconnected_jobs_are_observed_and_mismatched_receipts_never_arm_cancellation() {
    let now = Instant::now();
    let mut snapshot = page();
    let mut other = job("irrelevant", "running");
    other["target_id"] = "managed-binary:other".into();
    snapshot["install_jobs"] = json!([other, job("old", "error"), job("mine", "leased")]);
    let mut p = load(snapshot, now);
    assert!(p.can_cancel());
    assert!(!p.waiting() && p.tick(now).is_none());
    p.choose(now);
    assert!(p.review().is_none());
    let check = p.tick(now + Duration::from_secs(3)).unwrap();
    assert_eq!(check["type"], "inference:platform:get");
    for k in [
        "id",
        "target_id",
        "runtime_id",
        "backend",
        "tag",
        "operation",
        "status",
    ] {
        let mut p = load(page(), now);
        p.choose(now);
        let cmd = p.confirm(now).unwrap();
        let mut receipt = job("valid", "running");
        receipt["request_id"] = cmd["request_id"].clone();
        receipt[k] = "".into();
        p.receive(&receipt, now);
        assert!(!p.can_cancel() && p.data.is_none());
    }
}

#[test]
fn installation_output_includes_only_known_phases_and_status() {
    let mut row = job("run1", "running");
    row["logs"] = json!([
        "Checking llama.cpp release",
        "sensitive-value",
        "Downloading llama.cpp"
    ]);
    let status = Job::parse(&row).unwrap();
    assert_eq!(
        status.output,
        "Checking llama.cpp release\nDownloading llama.cpp\nrunning"
    );
}
