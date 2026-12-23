use super::*;
use serde_json::json;

#[test]
fn reports_preserve_cost_qualifiers_and_absence() {
    assert_eq!(price(&json!(0.004), "estimated"), "$0.0040*");
    assert_eq!(price(&json!(0), "exact"), "$0.00");
    assert_eq!(price(&json!(12.3), "partial"), "$12.30*");
    assert_eq!(price(&Value::Null, "exact"), DASH);
    assert_eq!(price(&json!(0), "unavailable"), DASH);
    assert_eq!(price(&json!(-5), "estimated"), DASH);
    assert_eq!(count(&json!(1700212)), "1,700,212");
    assert_eq!(compact(1250.), "1.2K");
    assert!(frame(Some(&json!({"type":"cloud:usage"})), "model:usage").is_none());
}

fn render(kind: usize, data: Option<&Value>, width: f32) -> FullOutput {
    let context = Context::default();
    context.set_fonts(crate::art::desktop_fonts());
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 3000.))),
        ..Default::default()
    };
    let mut out = context.run_ui(input, |ui| {
        match kind {
            0 => assert!(!inference(ui, data, true)),
            1 => cloud(ui, data, true),
            _ => models(ui, data, true),
        }
        assert!(
            ui.min_rect().right() <= width + 1.,
            "tab {kind} at {width} {:?}",
            ui.min_rect()
        );
    });
    out.textures_delta.clear();
    assert!(out.platform_output.commands.is_empty());
    out
}

#[test]
fn raw_host_frames_and_waiting_states_fit_compact_and_detached_overviews() {
    let local = json!({"type":"inference:telemetry","runtime_name":"llama.cpp","engine_ready":true,"state":"decode",
        "ts":10,"model":"a.gguf","decode_tps":3.4,"ttft_ms":250,"output_tokens":32,"prompt_tokens":84,
        "request_id":"test","time_to_last_token_s":1,"generation_time_s":0.6,"requests_per_second":0.2});
    let cloud = json!({"type":"cloud:usage","cloud_usage":{
        "period":"2026-12","total":{"cost_status":"exact","cost_usd":12.,"budget_usd":30.,"calls":12,"budget_used_pct":40.},
        "providers":{"sample":{"cost_usd":12.,"cost_status":"exact","calls":12,"limits":{"health":"operational","requests":{"used":3,"limit":80}}}}
    }});
    let row = json!({"key":"local:small","model":"small","provider":"local","tokens":1200,"successful_requests":2,"failed_requests":1});
    let models = json!({"type":"model:usage","model_usage":{
        "days":30,"models":[row],"daily":[{"date":"2026-12-05","models":[row]}],
        "totals":{"requests":3,"successful_requests":2,"failed_requests":1,"tokens":1200,"local_requests":3,"cloud_requests":0}
    }});
    for width in [360., 940.] {
        for (kind, (frame, heading)) in [
            (&local, "Inference pulse"),
            (&cloud, "Monthly burn"),
            (&models, "Tokens per day"),
        ]
        .into_iter()
        .enumerate()
        {
            let out = render(kind, Some(frame), width);
            assert!(
                out.shapes
                    .iter()
                    .any(|item| matches!(&item.shape,Shape::Text(t) if t.galley.text()==heading))
            );
            render(kind, None, width);
        }
    }
}
