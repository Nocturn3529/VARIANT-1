use super::{fixture::Helper, *};
use crate::models::{ChatClient, ChatOptions, Discovery, ModelAccess, ModelCatalog};
use axum::{response::IntoResponse, Json};
use std::{collections::BTreeMap, future::pending};
use tokio::sync::mpsc;

const FREE: &str = "qwen/qwen4-max:free";
const PAID: &str = "qwen/qwen4-max";
const STEP: &str = "stepfun/step-3.7-flash:free";
const HY: &str = "tencent/hy4-flash:free";
const FLAT: &str = "vendor/flat:free";
const SOLAR: &str = "upstage/solar-mini4:free";
const LONGCAT: &str = "meituan/longcat-2.5:free";

fn rows() -> Vec<Value> {
    vec![
        json!({"id":FREE,"context_length":1_000_000,"supported_parameters":["tools","reasoning_effort","reasoning"],
            "reasoning":{"mandatory":false,"default_enabled":true,"default_effort":"high","supported_efforts":["xhigh","high","low","none","low","unsupported"]}}),
        json!({"id":PAID,"context_length":123_456,"supported_parameters":["tools"]}),
        json!({"id":STEP,"context_length":262_144,"supported_parameters":["reasoning"],
            "reasoning":{"mandatory":true,"default_effort":"medium","supported_efforts":["high","medium","low","none","off"]}}),
        json!({"id":HY,"supported_parameters":["reasoning"],"reasoning":{"mandatory":false,"default_enabled":true}}),
        json!({"id":FLAT,"supported_parameters":["reasoning_effort"],"reasoning":{"default_effort":"high","supported_efforts":["low","high"]}}),
        json!({"id":SOLAR,"supported_parameters":["reasoning"],
            "reasoning":{"mandatory":false,"default_enabled":false,"default_effort":"medium","supported_efforts":["medium","none","max"]}}),
        json!({"id":LONGCAT,"supported_parameters":["tools","reasoning"]}),
    ]
}

fn settings() -> Value {
    json!({"mode":"cloud","cloud":{"provider":"hermes","model":FREE},
        "action_surface":{"support_matrix":[
            {"profile":"trusted-local.v1","provider":"hermes","model":"*","adapter":"openai.*","status":"canary"}]}})
}

fn catalog(rows: Vec<Value>) -> ModelCatalog {
    ModelCatalog::with_discovered(
        &settings(),
        None,
        &BTreeMap::from([("hermes".into(), rows)]),
    )
    .unwrap()
}

fn route(id: &str) -> Value {
    json!({"mode":"cloud","provider":"hermes","model":id})
}

fn request(profile: &ChatProfile, minimum: bool) -> Value {
    let options = ChatOptions {
        reasoning_budget: minimum.then_some(0),
        ..Default::default()
    };
    profile
        .prepare(&[json!({"role":"user","content":"synthetic"})], &options)
        .unwrap()
        .payload
}

#[test]
fn exact_tier_context_and_control_choices_follow_a_checked_model() {
    let helper = DesktopProvider::Hermes;
    let cfg = settings();
    assert!(ModelCatalog::from_settings(&cfg).unwrap().is_empty());
    assert!(Discovery::desktop(&cfg, helper).is_ok());
    assert!(!ModelAccess::permits_shared_key(&cfg["cloud"], "hermes"));
    assert!(ChatProfile::builtin("hermes", FREE).is_err());
    assert!(ChatProfile::builtin_loopback("hermes", FREE, helper.base()).is_err());
    let live = catalog(rows());
    let free = live.resolve(&route(FREE)).unwrap();
    let paid = live.resolve(&route(PAID)).unwrap();
    assert_eq!(free.limit, Some(1_000_000));
    assert_eq!(paid.limit, Some(123_456));
    assert_eq!(
        free.reasoning_options()["reasoning_efforts"],
        json!(["none", "low", "high", "xhigh"])
    );
    assert_eq!(free.reasoning_options()["default_reasoning_effort"], "high");
    assert_eq!(paid.reasoning_options()["reasoning_supported"], false);
    assert!(free.profile.clone().with_api_key("fixture-key").is_err());
    assert!(free.profile.clone().with_bearer("fixture-key").is_err());
    assert!(live.profile_for(&route("Qwen/qwen4-max:free")).is_none());
    assert!(live.profile_for(&route("qwen/qwen4-max:paid")).is_none());
    assert!(catalog(vec![json!({"id":PAID})]).default.is_null());
    for (id, key, value) in [
        (FREE, "reasoning_effort", json!("max")),
        (PAID, "reasoning_effort", json!("high")),
        (STEP, "reasoning_effort", json!("none")),
        (STEP, "reasoning_enabled", json!(false)),
        (LONGCAT, "reasoning_enabled", json!(true)),
        (HY, "reasoning_effort", json!("high")),
    ] {
        let mut current = route(id);
        current[key] = value;
        assert!(live.normalized_route(&current).is_none());
        assert!(live.profile_for(&current).is_none());
    }
    let mut override_cfg = cfg.clone();
    override_cfg["cloud"]["context_windows"][format!("hermes/{FREE}")] = json!(1234);
    override_cfg["action_surface"]["support_matrix"].as_array_mut().unwrap().push(
        json!({"profile":"trusted-local.v1","provider":"hermes","model":PAID,"status":"denied"}));
    let filtered = ModelCatalog::with_discovered(
        &override_cfg,
        None,
        &BTreeMap::from([("hermes".into(), rows())]),
    )
    .unwrap();
    assert_eq!(filtered.resolve(&route(FREE)).unwrap().limit, Some(1234));
    assert!(filtered.resolve(&route(PAID)).is_none());
}

#[test]
fn nested_flat_mandatory_toggle_and_minimum_wire_fields_are_distinct() {
    let live = catalog(rows());
    for (id, change, min, expected) in [
        (
            FREE,
            json!({}),
            false,
            json!({"enabled":true,"effort":"high"}),
        ),
        (
            FREE,
            json!({"reasoning_effort":"xhigh"}),
            false,
            json!({"enabled":true,"effort":"xhigh"}),
        ),
        (
            FREE,
            json!({"reasoning_effort":"none"}),
            false,
            json!({"enabled":false}),
        ),
        (FREE, json!({}), true, json!({"enabled":false})),
        (
            STEP,
            json!({}),
            false,
            json!({"enabled":true,"effort":"medium"}),
        ),
        (
            STEP,
            json!({}),
            true,
            json!({"enabled":true,"effort":"low"}),
        ),
        (HY, json!({}), false, Value::Null),
        (
            HY,
            json!({"reasoning_enabled":false}),
            false,
            json!({"enabled":false}),
        ),
        (
            HY,
            json!({"reasoning_enabled":true}),
            false,
            json!({"enabled":true}),
        ),
        (
            HY,
            json!({"reasoning_enabled":true}),
            true,
            json!({"enabled":false}),
        ),
        (LONGCAT, json!({}), true, Value::Null),
        (PAID, json!({}), false, Value::Null),
        (SOLAR, json!({}), false, json!({"enabled":false})),
        (
            SOLAR,
            json!({"reasoning_effort":"medium"}),
            false,
            json!({"enabled":true,"effort":"medium"}),
        ),
    ] {
        let mut current = route(id);
        current
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let payload = request(&live.profile_for(&current).unwrap(), min);
        assert_eq!(payload["model"], id);
        assert_eq!(
            payload.get("reasoning"),
            (!expected.is_null()).then_some(&expected),
            "{current}"
        );
        assert!(payload.get("reasoning_effort").is_none());
    }
    let flat = live.profile_for(&route(FLAT)).unwrap();
    for (minimum, level) in [(true, "low"), (false, "high")] {
        let payload = request(&flat, minimum);
        assert_eq!(payload["reasoning_effort"], level);
        assert!(payload.get("reasoning").is_none());
    }
}

#[tokio::test]
async fn a_new_contract_never_receives_prepared_text() {
    let health = || {
        Json(json!({"status":"ok","upstream":"Nous Portal","authenticated":true})).into_response()
    };
    let models = |list: Vec<Value>| Json(json!({"object":"list","data":list})).into_response();
    let mut changed = rows();
    changed[0]["supported_parameters"] = json!(["reasoning_effort"]);
    let response=([("content-type","text/event-stream")],"data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").into_response();
    let server = Helper::start(vec![
        health(),
        models(rows()),
        health(),
        models(rows()),
        response,
        health(),
        models(changed),
        health(),
        models(rows()[1..].to_vec()),
    ])
    .await;
    let checked = DesktopProvider::Hermes
        .discover(&super::fixture::client(), &server.base, None)
        .await;
    let live = catalog(checked.details);
    let mut profile = live.profile_for(&route(FREE)).unwrap();
    profile.url = format!("{}/chat/completions", server.base);
    profile.base_url = server.base.clone();
    let client = ChatClient::loopback().unwrap();
    let make = || {
        profile
            .prepare(
                &[json!({"role":"user","content":"private-fixture"})],
                &ChatOptions::default(),
            )
            .unwrap()
    };
    let (tx, _rx) = mpsc::channel(8);
    let mut altered = make();
    altered.payload["model"] = json!(PAID);
    assert!(matches!(
        client.stream(altered, tx.clone(), pending()).await,
        Err(ResponseError::Configuration)
    ));
    let first = client.stream(make(), tx.clone(), pending()).await.unwrap();
    assert_eq!(first.text, "reply");
    for _ in 0..2 {
        assert!(matches!(
            client.stream(make(), tx.clone(), pending()).await,
            Err(ResponseError::Configuration)
        ));
    }
    let sent = server.submitted();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["model"], FREE);
    assert_eq!(
        sent[0]["reasoning"],
        json!({"enabled":true,"effort":"high"})
    );
    assert_eq!(sent[0]["messages"][0]["content"], "private-fixture");
}
