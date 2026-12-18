use super::*;

#[test]
fn completion_reveals_other_active_request_and_never_counts_twice() {
    let mut live = Live::default();
    let first = live.begin("/private/model.gguf", "chat", 2.);
    let frame = live.snapshot(&Value::Null, 2.);
    assert_eq!(frame["state"], "prefill");
    assert_eq!(frame["model"], "model.gguf");
    assert!(!frame.to_string().contains("private"));
    let second = live.begin("other.gguf", "gateway", 3.);
    live.active.get_mut(&second).unwrap().token();
    let current = live.snapshot(&Value::Null, 3.);
    assert_eq!(current["state"], "decode");
    assert_eq!(current["active_requests"], 2);
    assert_ne!(frame["request_id"], current["request_id"]);
    live.finish(second, "cancelled", 4.).unwrap();
    assert!(live.finish(second, "error", 5.).is_none());
    let visible = live.snapshot(&Value::Null, 6.);
    assert_eq!(visible["active_requests"], 1);
    assert_eq!(visible["request_id"], frame["request_id"]);
    assert_eq!(visible["rolling_cancelled"], 1);
    assert_eq!(visible["rolling_failed"], 0);
    live.finish(first, "error", 7.).unwrap();
    let failed = live.snapshot(&Value::Null, 7.);
    assert_eq!(failed["state"], "error");
    assert_eq!(failed["rolling_failed"], 1);
    assert_eq!(failed["active_requests"], 0);
}

#[test]
fn timings_prefer_actual_counts_over_estimated_stream_chunks() {
    let mut sample = Sample::default();
    sample.token(0.1);
    sample.token(0.2);
    sample.timings(&json!({"prompt_n":6,"cache_n":2,"predicted_n":1}));
    sample.timings(&json!({"predicted_n":8,"predicted_per_second":20,"predicted_ms":400}));
    let first = sample.metrics();
    assert_eq!(first["prompt_tokens"], 8);
    assert_eq!(first["output_tokens"], 8);
    assert_eq!(first["cache_hit_pct"], 25.);
    assert_eq!(first["ttft_ms"], 100.);
    assert_eq!(first["generation_time_s"], 0.4);
    assert_eq!(first["tpot_ms"], 50.);
    sample.usage(&Usage {
        output_tokens: Some(9),
        ..Usage::default()
    });
    sample.timings(&json!({"predicted_n":3,"cache_n":-10,"prompt_n":1e17,"predicted_ms":-1}));
    let complete = sample.metrics();
    assert_eq!(complete["output_tokens"], 9);
    assert_eq!(complete["cached_prompt_tokens"], 2);
    assert_eq!(complete["prompt_tokens"], 8);
    assert_eq!(complete["generation_time_s"], 0.4);
}

#[test]
fn rolling_counts_age_out_without_replaying_older_requests() {
    let mut live = Live::default();
    for _ in 0..520 {
        let key = live.begin("model", "gateway", 1.);
        live.finish(key, "complete", 2.).unwrap();
    }
    let frame = live.snapshot(&Value::Null, 3.);
    assert_eq!(frame["rolling_completed"], 512);
    assert_eq!(frame["rolling_success_pct"], 100.);
    live.trim(Instant::now() + STARTS + Duration::from_secs(1));
    assert!(live.starts.is_empty());
    assert_eq!(live.finished.len(), 512);
    live.trim(Instant::now() + WINDOW + Duration::from_secs(1));
    let frame = live.snapshot(&Value::Null, 0.);
    assert_eq!(frame["rolling_completed"], 0);
    assert_eq!(frame["active_requests"], 0);
    assert_eq!(frame["status"], "complete");
}
