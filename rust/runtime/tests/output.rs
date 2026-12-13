use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;
use tempfile::tempdir;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::output::{Output, OutputLimits, OUTPUT_EVENT_SCHEMA};

#[test]
fn worker_fixture_and_raw_stream_events_are_recorded_in_output_order() -> Result<()> {
    let dir = tempdir()?;
    let mut output = Output::new(Arc::new(ArtifactStore::open(dir.path())?), "chat");
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../backend/tests/fixtures/kernel_protocol.json"
    ))?;
    for index in [3, 2, 4] {
        output.push(&serde_json::from_str(
            fixture["repl"][index]["line"].as_str().unwrap(),
        )?)?;
    }
    let evidence = output.evidence();
    assert_eq!(evidence["schema"], OUTPUT_EVENT_SCHEMA);
    assert_eq!(evidence["events"][0]["type"], "stream");
    assert_eq!(evidence["events"][0]["name"], "stdout");
    assert_eq!(evidence["events"][1]["sequence"], 2);
    assert_eq!(evidence["events"][1]["type"], "execute_result");
    assert_eq!(evidence["events"][1]["execution_count"], 1);
    assert_eq!(output.text(), "नमस्ते 🌏\n42");
    assert_eq!(output.projection()["output_evidence"]["events"], 2);
    Ok(())
}

#[test]
fn display_updates_and_delayed_clear_change_visibility_without_erasing_evidence() -> Result<()> {
    let dir = tempdir()?;
    let store = Arc::new(ArtifactStore::open(dir.path())?);
    let mut output = Output::new(store.clone(), "chat");
    output.push(&json!({"type":"display","display_id":"view","data":{"text/plain":"initial"}}))?;
    output.push(&json!({"type":"update_display","display_id":"view","data":{"text/plain":"fallback","image/png":"AAECAw=="}, "metadata":{"width":100}}))?;
    let projection = output.projection();
    let item = &projection["artifacts"][0];
    assert_eq!(item["kind"], "kernel_display_body");
    assert_eq!(item["media_type"], "image/png");
    let key = item["ref"].as_str().unwrap();
    assert_eq!(store.read_bytes_scoped(key, "chat")?, [0, 1, 2, 3]);
    assert!(store.read_bytes_scoped(key, "other").is_err());
    assert!(!output.text().contains("initial"));
    assert!(output.text().contains(key));
    output.push(&json!({"type":"clear_output","wait":true}))?;
    assert_eq!(output.text(), projection["text"]);
    output.push(&json!({"type":"stderr","text":"final\n"}))?;
    assert_eq!(output.text(), "final");
    assert_eq!(output.projection()["artifacts"], json!([]));
    let evidence = output.evidence();
    assert_eq!(
        evidence["events"][0]["data"]["text/plain"]["data"],
        "initial"
    );
    assert_eq!(evidence["events"][1]["type"], "update_display_data");
    assert_eq!(
        evidence["events"][1]["data"]["image/png"]["artifact"],
        *item
    );
    assert_eq!(evidence["events"][1]["metadata"]["data"]["width"], 100);
    assert_eq!(
        evidence["events"][1]["transient"]["data"]["display_id"],
        "view"
    );
    assert_eq!(evidence["events"][2]["type"], "clear_output");
    assert_eq!(evidence["events"][3]["name"], "stderr");
    assert_eq!(evidence["bounds"]["artifact_bytes"], 4);
    Ok(())
}

#[test]
fn deferred_stream_tail_does_not_revive_cleared_text() -> Result<()> {
    let dir = tempdir()?;
    let store = Arc::new(ArtifactStore::open(dir.path())?);
    let mut output = Output::with_limits(
        store,
        "chat",
        OutputLimits {
            max_cell_bytes: 128,
            max_events: 3,
            ..OutputLimits::default()
        },
    );
    for frame in [
        json!({"type":"stdout","text":"old header\n","output_position":1}),
        json!({"type":"clear_output","wait":true,"output_position":3}),
        json!({"type":"stderr","text":"latest verdict\n","output_position":4}),
        json!({"type":"stdout","text":"old tail\n","output_position":2,"deferred":true}),
    ] {
        output.push(&frame)?;
    }
    let evidence = output.evidence();
    assert_eq!(evidence["events"][1]["type"], "clear_output");
    assert_eq!(evidence["events"][2]["sequence"], 3);
    assert_eq!(evidence["bounds"]["dropped_events"], 1);
    assert_eq!(evidence["events"][0]["body"]["data"], "old tail\n");
    assert_eq!(evidence["bounds"]["dropped_bytes"], 11);
    assert!(output.text().contains("latest verdict"));
    assert!(!output.text().contains("old"));
    Ok(())
}

#[test]
fn a_late_clear_takes_precedence_when_only_one_evidence_slot_is_available() -> Result<()> {
    let dir = tempdir()?;
    let mut output = Output::with_limits(
        Arc::new(ArtifactStore::open(dir.path())?),
        "chat",
        OutputLimits {
            max_events: 1,
            ..OutputLimits::default()
        },
    );
    output.push(&json!({"type":"stdout","text":"after","output_position":2}))?;
    output.push(&json!({"type":"clear_output","wait":true,"output_position":1}))?;
    let evidence = output.evidence();
    assert_eq!(evidence["events"][0]["type"], "clear_output");
    assert_eq!(evidence["bounds"]["dropped_bytes"], 5);
    assert_eq!(output.text(), "after");
    Ok(())
}

#[test]
fn unicode_sampling_worker_loss_and_stale_counts_are_independent() -> Result<()> {
    let dir = tempdir()?;
    let store = Arc::new(ArtifactStore::open(dir.path())?);
    let mut output = Output::with_limits(
        store.clone(),
        "chat",
        OutputLimits {
            max_message_bytes: 4,
            max_cell_bytes: 4,
            ..OutputLimits::default()
        },
    );
    output.push(&json!({"type":"stdout","text":"€😀"}))?;
    output.push(&json!({"type":"stderr","text":"","worker_dropped_bytes":13}))?;
    output.stale();
    let projection = output.projection();
    assert_eq!(
        projection["truncation"],
        json!({
            "admitted_bytes":3,"admitted_events":1,"dropped_bytes":4,"dropped_events":0,
            "stale_events":1,"worker_dropped_bytes":13,
        })
    );
    let key = projection["artifacts"][0]["ref"].as_str().unwrap();
    assert_eq!(store.read_bytes_scoped(key, "chat")?, "€😀".as_bytes());
    assert!(output.text().starts_with("€\n[worker stream"));
    assert!(!output.text().contains('�'));
    let evidence = output.evidence();
    assert_eq!(evidence["bounds"]["artifact_bytes"], 7);
    assert_eq!(evidence["bounds"]["worker_dropped_bytes"], 13);
    assert_eq!(evidence["bounds"]["stale_events"], 1);
    Ok(())
}

#[test]
fn bounded_events_keep_first_and_last_and_count_evicted_bytes() -> Result<()> {
    let dir = tempdir()?;
    let mut output = Output::with_limits(
        Arc::new(ArtifactStore::open(dir.path())?),
        "chat",
        OutputLimits {
            max_events: 2,
            max_message_bytes: 128,
            max_cell_bytes: 256,
            max_mime_bytes: 128,
            ..OutputLimits::default()
        },
    );
    for n in 0..1000 {
        output.push(&json!({"type":"stdout","text":format!("event-{n:03}\n")}))?;
    }
    let e = output.evidence();
    assert_eq!(e["events"][0]["body"]["data"], "event-000\n");
    assert_eq!(e["events"][1]["body"]["data"], "event-999\n");
    assert_eq!(e["bounds"]["dropped_events"], 998);
    assert_eq!(e["bounds"]["dropped_bytes"], 9980);
    assert_eq!(e["bounds"]["inline_bytes"], 20);
    assert!(output.text().ends_with("event-999"));
    Ok(())
}

#[test]
fn binary_invalid_oversized_and_exhausted_cell_bodies_are_explicitly_omitted() -> Result<()> {
    let dir = tempdir()?;
    let mut output = Output::with_limits(
        Arc::new(ArtifactStore::open(dir.path())?),
        "chat",
        OutputLimits {
            max_artifact_bytes: 3,
            max_cell_artifact_bytes: 4,
            ..OutputLimits::default()
        },
    );
    for data in ["invalid!", "AQIDBA==", "AQID", "BAU="] {
        output.push(&json!({"type":"display","data":{"image/png":data}}))?;
    }
    let e = output.evidence();
    assert_eq!(
        e["events"][0]["data"]["image/png"]["reason"],
        "invalid_base64"
    );
    assert_eq!(
        e["events"][1]["data"]["image/png"]["reason"],
        "artifact_limit"
    );
    assert_eq!(e["events"][2]["data"]["image/png"]["storage"], "artifact");
    assert_eq!(
        e["events"][3]["data"]["image/png"]["reason"],
        "artifact_limit"
    );
    assert_eq!(e["bounds"]["dropped_bodies"], 3);
    assert_eq!(e["bounds"]["dropped_bytes"], 6);
    assert_eq!(e["bounds"]["artifact_bytes"], 3);
    Ok(())
}

#[test]
fn control_namespace_diagnostics_and_traceback_are_bounded_and_separate() -> Result<()> {
    let dir = tempdir()?;
    let mut output = Output::new(Arc::new(ArtifactStore::open(dir.path())?), "chat");
    output.push(&json!({"type":"namespace_delta","content":{
        "schema":"variant1.kernel-namespace-delta.v1",
        "updated":["answer","answer"], "retained":["data"],"updated_omitted":3,
        "inventory":["answer","answer","_hidden","not valid","π"],"inventory_omitted":2
    }}))?;
    output.push(&json!({"type":"execution_control","content":{
        "schema":"variant1.kernel-execution-control.v1","terminate":true,"observation":"finished"
    }}))?;
    output.push(&json!({"type":"result","data":{"application/json":{"x":[1,2],"value":true}}}))?;
    assert_eq!(
        output.text(),
        "{\"value\": true, \"x\": [1, 2]}\n\nfinished"
    );
    let lines: Vec<_> = (0..40)
        .map(|n| format!("\x1b[31mtrace-{n}\x1b[0m"))
        .collect();
    output.push(&json!({"type":"error","name":"TypeError","message":"bad","traceback":lines}))?;
    for n in 0..50 {
        output.push(&json!({"type":"diagnostic","message":format!("diagnostic-{n}")}))?;
    }
    assert_eq!(output.error_name(), "TypeError");
    assert_eq!(output.error_value(), "bad");
    assert_eq!(output.diagnostic_tail().lines().count(), 32);
    assert!(output.text().ends_with("TypeError: bad\nfinished"));
    assert!(!output.text().contains('\x1b'));
    assert_eq!(output.projection()["terminate"], true);
    assert_eq!(
        output.evidence()["namespace_delta"]["updated"],
        json!(["answer"])
    );
    let (inventory, omitted) = output.namespace_inventory();
    assert_eq!(inventory.unwrap(), ["answer", "π"]);
    assert_eq!(omitted, 2);
    let e = output.evidence();
    assert_eq!(e["events"][1]["traceback"]["data"][0], "trace-16");
    assert_eq!(e["bounds"]["admitted_events"], 2);
    Ok(())
}
