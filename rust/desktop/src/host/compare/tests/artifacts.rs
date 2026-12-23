use super::*;

fn inspect(value: &Value) -> Result<Report, Failure> {
    report::parse(value.to_string().as_bytes(), 0, Source::Standalone, true)
}

fn checked() -> Value {
    let mut data = sample();
    let before = json!({"objects":0,"grants":2,"semantic_grants":0,"retired_scopes":1});
    let added = json!({"objects":2,"grants":1,"semantic_grants":2,"retired_scopes":1});
    data["stores"] = json!({"artifacts":before});
    data["trial_profile"]["stores"] = json!({"artifacts":{
        "objects":2,"grants":3,"semantic_grants":2,"retired_scopes":2
    }});
    for pointer in ["/verified_upgrades", "/trial_profile/verified_upgrades"] {
        data.pointer_mut(pointer)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(json!("artifacts"));
    }
    data["artifact_integrity"] = json!({"status":"verified","objects":1,"bytes":0});
    data["trial_profile"]["artifact_integrity"] =
        json!({"status":"verified","objects":2,"bytes":51});
    data["verified_artifacts"] = json!({"status":"retained","retained":before,"added":added});
    data
}

#[test]
fn integrity_is_explicit_and_distinguishes_backfilled_files_from_saved_rows() {
    let data = checked();
    assert_eq!(parse(&data), Err(INVALID));
    assert!(parse(&sample()).unwrap().artifacts.is_none());
    assert_eq!(inspect(&sample()), Err(INVALID));
    let result = inspect(&data).unwrap().artifacts.unwrap();
    assert_eq!(
        result.original,
        Some(Files {
            objects: 1,
            bytes: 0
        })
    );
    assert_eq!(
        result.trial,
        Some(Files {
            objects: 2,
            bytes: 51
        })
    );
    assert_eq!(result.rows.len(), 4);
    assert_eq!(result.rows[0].retained, Some(0));
    assert_eq!(result.rows[0].added, 2);
    assert_eq!(result.rows[1].retained, Some(2));
}

#[test]
fn missing_index_is_distinct_from_empty_and_never_proves_retention() {
    let mut data = sample();
    data["artifact_integrity"] = json!({"status":"no_index"});
    data["trial_profile"]["artifact_integrity"] = json!({"status":"no_index"});
    data["verified_artifacts"] = json!({"status":"no_original_index"});
    let a = inspect(&data).unwrap().artifacts.unwrap();
    assert_eq!(
        a,
        Artifacts {
            original: None,
            trial: None,
            rows: vec![]
        }
    );
    data["trial_profile"] = checked()["trial_profile"].clone();
    let b = inspect(&data).unwrap().artifacts.unwrap();
    assert!(b.original.is_none() && b.trial.is_some() && b.rows.is_empty());
    data["verified_artifacts"] = checked()["verified_artifacts"].clone();
    assert_eq!(inspect(&data), Err(INVALID));
}

#[test]
fn refuses_missing_or_inconsistent_integrity_results_without_showing_data() {
    for (pointer, value) in [
        ("/verified_artifacts", Value::Null),
        ("/artifact_integrity/objects", json!(3)),
        ("/artifact_integrity/bytes", json!(52)),
        ("/trial_profile/verified_upgrades", json!(["conversations"])),
        ("/trial_profile/stores/artifacts", Value::Null),
        (
            "/trial_profile/artifact_integrity",
            json!({"status":"no_index"}),
        ),
        ("/trial_profile/artifact_integrity/objects", json!(1)),
        ("/verified_artifacts/retained/grants", json!(1)),
        ("/verified_artifacts/added/retired_scopes", json!(u64::MAX)),
        (
            "/verified_artifacts/added/semantic_grants",
            json!("private-sentinel"),
        ),
        ("/verified_artifacts/added/objects", json!(1)),
        ("/verified_artifacts/status", json!("no_original_index")),
    ] {
        let mut data = checked();
        *data.pointer_mut(pointer).unwrap() = value;
        assert_eq!(inspect(&data), Err(INVALID), "{pointer}");
    }
    let raw = checked()
        .to_string()
        .replace("\"bytes\":51", "\"bytes\":51,\"bytes\":51");
    assert_eq!(
        report::parse(raw.as_bytes(), 0, Source::Standalone, true),
        Err(INVALID)
    );
}
