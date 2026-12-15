use super::*;

fn record() -> Value {
    let mut data = sample();
    data["verified_upgrades"] = json!(["conversations", "work"]);
    data["warnings"] = json!(["review_job_ownership"]);
    data["status"] = json!("review");
    data["work_recovery"] = json!({
        "queued_jobs":11, "queued_automations":1, "host_review":{
            "conflicting_child":{"queued":0,"continuation":0,"retry":0,"held":4},
            "python_recipe":{"queued":1,"continuation":1,"retry":1,"held":3},
            "unmatched_child":{"queued":0,"continuation":0,"retry":2,"held":0},
            "python_extension":{"queued":0,"continuation":0,"retry":1,"held":1},
            "python_install":{"queued":2,"continuation":2,"retry":0,"held":0}
        }
    });
    data
}

#[test]
fn separates_queue_findings_even_when_totals_match() {
    let mut data = record();
    data["warnings"] = json!(["review_job_ownership", "trial_needs_review"]);
    let trial = &mut data["trial_profile"];
    trial["verified_upgrades"] = json!(["conversations", "work"]);
    trial["warnings"] = json!(["review_job_ownership"]);
    trial["status"] = json!("review");
    trial["work_recovery"] = json!({
        "queued_jobs":11,"queued_automations":1,
        "host_review":{"python_recipe":{"queued":0,"continuation":7,"retry":3,"held":0}}
    });
    let result = parse(&data).unwrap();
    assert_eq!(result.original_jobs.len(), 5);
    assert_eq!(result.original_jobs[0].queued, 2);
    assert_eq!(result.original_jobs[1].held, 3);
    assert_eq!(result.original_jobs[4].held, 4);
    assert_eq!(
        result.trial_jobs,
        [Jobs {
            label: "Python model launches",
            queued: 0,
            continuation: 7,
            retry: 3,
            held: 0
        }]
    );
    let plain = parse(&sample()).unwrap();
    assert!(plain.original_jobs.is_empty() && plain.trial_jobs.is_empty());
}

#[test]
fn other_pending_work_is_never_reported_as_a_python_handoff() {
    let mut data = sample();
    data["verified_upgrades"] = json!(["conversations", "work"]);
    data["work_recovery"] = json!({"queued_jobs":2,"queued_automations":2,"unknown_effect_jobs":1});
    assert!(parse(&data).unwrap().original_jobs.is_empty());
    data["status"] = json!("review");
    data["warnings"] = json!(["review_job_ownership"]);
    assert_eq!(parse(&data), Err(INVALID));
    data.as_object_mut().unwrap().remove("work_recovery");
    assert_eq!(parse(&data), Err(INVALID));
}

#[test]
fn ownership_counts_require_an_upgrade_and_a_complete_matching_notice() {
    for (pointer, value) in [
        ("/warnings", json!(["unfinished_work"])),
        ("/verified_upgrades", json!(["conversations"])),
        ("/work_recovery/queued_jobs", json!(10)),
        ("/work_recovery/queued_automations", json!(12)),
        ("/work_recovery/host_review", json!({})),
        ("/work_recovery/host_review", json!({"private":1})),
        ("/work_recovery/host_review/python_recipe", Value::Null),
        (
            "/work_recovery/host_review/python_recipe",
            json!({"queued":1}),
        ),
        ("/work_recovery/host_review/unmatched_child/retry", json!(0)),
        (
            "/work_recovery/host_review/python_install/held",
            json!(u64::MAX),
        ),
        (
            "/work_recovery/host_review/python_install/queued",
            json!(u64::MAX),
        ),
        (
            "/work_recovery/host_review/python_extension/retry",
            json!(true),
        ),
    ] {
        let mut data = record();
        *data.pointer_mut(pointer).unwrap() = value;
        assert_eq!(parse(&data), Err(INVALID), "{pointer}");
    }
}

#[test]
fn saved_automation_results_share_only_the_automation_budget() {
    let mut data = record();
    data["work_recovery"]["host_review"]["python_automation"] =
        json!({"queued":0,"continuation":0,"retry":1,"held":0});
    let result = parse(&data).unwrap();
    assert_eq!(result.original_jobs.len(), 6);
    let receipt = &result.original_jobs[5];
    assert_eq!(receipt.label, "Python automation results");
    assert_eq!(receipt.retry, 1);
    for (field, n) in [
        ("queued", 1),
        ("continuation", 1),
        ("held", 1),
        ("retry", 0),
        ("retry", 2),
    ] {
        let mut bad = data.clone();
        bad["work_recovery"]["host_review"]["python_automation"][field] = json!(n);
        assert_eq!(parse(&bad), Err(INVALID));
    }
    data["work_recovery"]["queued_jobs"] = json!(1);
    data["work_recovery"]["host_review"] = json!({"python_automation":
        {"queued":0,"continuation":0,"retry":1,"held":0}});
    assert_eq!(parse(&data).unwrap().original_jobs.len(), 1);
    data["work_recovery"]["host_review"]["python_automation"] =
        json!({"queued":0,"continuation":1,"retry":0,"held":0});
    let resumed = parse(&data).unwrap();
    assert_eq!(resumed.original_jobs[0].retry, 0);
    assert_eq!(resumed.original_jobs[0].continuation, 1);
    data["work_recovery"]["host_review"]["python_automation"]["retry"] = json!(u64::MAX);
    assert_eq!(parse(&data), Err(INVALID));
    data["work_recovery"]["host_review"]["python_automation"]["retry"] = json!(1);
    data["work_recovery"]["queued_jobs"] = json!(2);
    assert_eq!(parse(&data), Err(INVALID));
    data["work_recovery"]["queued_automations"] = json!(2);
    assert_eq!(parse(&data).unwrap().original_jobs[0].retry, 1);
    data["work_recovery"]["queued_automations"] = json!(0);
    assert_eq!(parse(&data), Err(INVALID));
}
