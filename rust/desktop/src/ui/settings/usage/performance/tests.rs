use super::*;
use crate::ui::settings::tests::render;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(4);
    d.active = "current".into();
    d.chats.entry(d.active.clone()).or_default().loaded = true;
    d.usage_summary = true;
    d.performance_summary = true;
    d
}

fn response(cmd: &Value) -> Value {
    let mut msg = cmd.clone();
    msg["ok"] = true.into();
    msg["result"] = json!({
        "schema":"variant1.performance-summary.v1",
        "system":{"logical_cpus":8,"cpu_percent":35.5,"total_bytes":8589934592u64,"available_bytes":2684354560u64},
        "local":{"window_s":300,"limit":512,"active":3,"completed":2,"failed":1,"cancelled":0,"output_tokens":100,"avg_decode_tps":17.1,"avg_first_token_ms":208}
    });
    msg
}

fn session(now: Instant) -> (Panel, Value) {
    let (mut p, cmd) = Panel::open(&deck(), now).unwrap();
    assert_eq!(cmd["type"], "model:usage:summary");
    assert!(p.check_performance(now).is_none());
    assert!(p.failed(&cmd));
    let sample = p.check_performance(now).unwrap();
    assert_ne!(sample["request_id"], cmd["request_id"]);
    assert_eq!(
        sample,
        json!({"type":"performance:summary","session_id":"current","request_id":sample["request_id"]})
    );
    assert!(p.check_performance(now).is_none());
    assert!(p.request(7, now).is_none());
    (p, sample)
}

#[test]
fn manual_read_refresh_and_return_are_separate_from_profile_totals() {
    for width in [270., 355., 590.] {
        let now = Instant::now();
        let (mut p, usage) = Panel::open(&deck(), now).unwrap();
        let ctx = Context::default();
        let (_, post) = render(&ctx, None, width, |ui| p.draw(ui, now));
        assert!(post.is_none());
        p.failed(&usage);
        let (labels, post) = render(&ctx, None, width, |ui| p.draw(ui, now));
        assert!(post.is_none());
        let (_, post) = render(&ctx, Some(labels["Performance…"]), width, |ui| {
            p.draw(ui, now)
        });
        let cmd = post.unwrap();
        assert_eq!(cmd["type"], "performance:summary");
        p.receive(&response(&cmd), now);
        let (labels, post) = render(&ctx, None, width, |ui| p.draw(ui, now));
        assert!(post.is_none());
        for text in [
            "35.5% CPU",
            "Memory  2.5 GiB available of 8.0 GiB",
            "3 active now",
            "Output tokens  100",
            "Average decode speed  17.1 tokens/s",
            "Average time to first token  208 ms",
        ] {
            assert!(labels.contains_key(text), "{text}");
        }
        let (_, post) = render(&ctx, Some(labels["Refresh"]), width, |ui| p.draw(ui, now));
        let refresh = post.unwrap();
        assert_ne!(refresh["request_id"], cmd["request_id"]);
        assert!(p.performance.is_none());
        let (labels, post) = render(&ctx, None, width, |ui| p.draw(ui, now));
        assert!(post.is_none());
        let (_, post) = render(&ctx, Some(labels["Back to usage"]), width, |ui| {
            p.draw(ui, now)
        });
        assert!(post.is_none() && !p.show_performance);
        p.receive(&response(&refresh), now);
        assert!(p.performance.is_none() && p.pending.is_none());
    }
}

#[test]
fn disabled_capability_navigation_and_stale_replies_drop_the_report() {
    let now = Instant::now();
    let mut d = deck();
    d.performance_summary = false;
    let (mut p, cmd) = Panel::open(&d, now).unwrap();
    p.failed(&cmd);
    assert!(p.check_performance(now).is_none());
    let (labels, _) = render(&Context::default(), None, 340., |ui| p.draw(ui, now));
    assert!(!labels.contains_key("Performance…"));
    let (mut p, cmd) = session(now);
    let mut msg = response(&cmd);
    msg["request_id"] = "elsewhere".into();
    p.receive(&msg, now);
    assert!(p.performance.is_none() && p.pending.is_some());
    p.receive(&response(&cmd), now + TIMEOUT);
    assert!(p.performance.is_none() && p.pending.is_none());
    let fresh = p.check_performance(now + TIMEOUT).unwrap();
    p.receive(&response(&cmd), now + TIMEOUT);
    assert!(p.performance.is_none() && p.pending.is_some());
    p.receive(&response(&fresh), now + TIMEOUT);
    assert!(p.performance.is_some() && !p.current(&d));
    d.performance_summary = true;
    assert!(p.current(&d));
    d.epoch += 1;
    assert!(!p.current(&d));
    d.epoch -= 1;
    d.active = "other".into();
    d.chats.entry(d.active.clone()).or_default().loaded = true;
    assert!(!p.current(&d));
    d.offline();
    assert!(!d.performance_summary);
}

#[test]
fn malformed_inconsistent_or_extra_data_cannot_enter_the_view() {
    let now = Instant::now();
    for (key, value) in [
        ("/ok", json!(false)),
        ("/session_id", json!("other")),
        ("/type", json!("model:usage:summary")),
        ("/result/schema", json!("old")),
        ("/result/system/logical_cpus", json!(0)),
        ("/result/system/logical_cpus", Value::Null),
        ("/result/system/total_bytes", Value::Null),
        ("/result/system/total_bytes", json!(0)),
        ("/result/system/cpu_percent", json!(101)),
        ("/result/system/cpu_percent", json!(-0.1)),
        ("/result/system/available_bytes", json!(u64::MAX)),
        ("/result/local/window_s", json!(500)),
        ("/result/local/limit", json!(128)),
        ("/result/local/active", json!(-1)),
        ("/result/local/completed", json!(0)),
        ("/result/local/failed", json!(511)),
        ("/result/local/cancelled", json!(u64::MAX)),
        ("/result/local/avg_decode_tps", json!(-1)),
        ("/result/local/avg_first_token_ms", json!(0)),
    ] {
        let (mut p, cmd) = session(now);
        let mut msg = response(&cmd);
        *msg.pointer_mut(key).unwrap() = value;
        p.receive(&msg, now);
        assert!(p.performance.is_none() && p.pending.is_none(), "{key}");
    }
    for target in ["", "/result", "/result/system", "/result/local"] {
        let (mut p, cmd) = session(now);
        let mut msg = response(&cmd);
        msg.pointer_mut(target).unwrap()["unexpected"] = "private".into();
        p.receive(&msg, now);
        assert!(p.performance.is_none());
    }
}

#[test]
fn missing_measurements_remain_unavailable_and_active_is_outside_the_limit() {
    let now = Instant::now();
    let (mut p, cmd) = session(now);
    let mut msg = response(&cmd);
    msg["result"]["system"] =
        json!({"logical_cpus":null,"cpu_percent":null,"total_bytes":null,"available_bytes":null});
    msg["result"]["local"] = json!({"window_s":300,"limit":512,"active":14,"completed":0,"failed":511,"cancelled":1,"output_tokens":0,"avg_decode_tps":null,"avg_first_token_ms":null});
    p.receive(&msg, now);
    assert!(p.performance.is_some());
    let (labels, post) = render(&Context::default(), None, 320., |ui| p.draw(ui, now));
    assert!(
        post.is_none()
            && labels.contains_key("CPU usage unavailable")
            && labels.contains_key("Memory unavailable")
    );
    assert!(!labels.keys().any(|s| s.starts_with("Average ")));
    msg["result"]["local"]["avg_decode_tps"] = 1.into();
    assert!(Report::parse(&msg["result"]).is_none());
    msg["result"]["local"]
        .as_object_mut()
        .unwrap()
        .remove("avg_decode_tps");
    assert!(Report::parse(&msg["result"]).is_none());
}
