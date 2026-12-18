use super::*;

fn config(helper: Helper) -> Value {
    json!({"name":helper.id(),"desktop_check":true,"auth_methods":[],"origin":"builtin",
        "custom":false,"api_style":"openai.chat_completions","auth_style":"desktop",
        "base_url":helper.endpoint(),"base_url_editable":false,"api_key_configured":false,"credential_count":0,
        "connection":{"state":"unchecked","detail":"Ignore this message","checked_at":0}})
}

fn panel(now: Instant, providers: Value) -> Accounts {
    with_revision(now, providers, Value::Null)
}

fn with_revision(now: Instant, providers: Value, revision: Value) -> Accounts {
    let (mut panel, get) = Accounts::open(now);
    assert_eq!(get["type"], "config:get");
    assert!(panel.check_helper(Helper::Ollama, now).is_none());
    let frame = json!({"type":"config","request_id":get["request_id"],"providers":providers,
        "credential_revision_by_provider":{"lmstudio":revision,"hermes":321}});
    assert!(panel.receive(parse(frame, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::Ready));
    assert!(!panel.take_model_refresh());
    panel
}

fn reply(cmd: &Value, state: &str) -> Value {
    json!({"type":"cloud:provider:checked","provider":cmd["provider"],"request_id":cmd["request_id"],
        "connection":{"state":state,"detail":"private value","checked_at":if state=="unchecked"{0.0}else{24.5}}})
}

#[test]
fn check_requires_an_exact_advertised_desktop_provider() {
    let now = Instant::now();
    for helper in Helper::ALL {
        for (name, value) in [
            ("auth_style", json!("api_key")),
            ("origin", json!("custom")),
            ("custom", json!(true)),
            ("api_style", json!("responses")),
            ("api_key_configured", json!(true)),
            ("credential_count", json!(1)),
            ("auth_methods", json!(["oauth"])),
            ("desktop_check", json!("true")),
            ("desktop_check", json!(false)),
            ("desktop_check", Value::Null),
            ("base_url_editable", json!(true)),
            ("base_url", json!("http://localhost:11434/v1")),
            ("base_url", json!("http://127.0.0.1:11434/v1#other")),
            ("name", json!("OLLAMA")),
            ("base_url", json!("http://other@127.0.0.1:11434/v1")),
            ("base_url", json!("http://127.0.0.1:11434/v1/")),
        ] {
            let mut provider = config(helper);
            provider[name] = value;
            let mut accounts = panel(now, json!([provider]));
            assert!(accounts.check_helper(helper, now).is_none(), "{name}");
        }
        let row = config(helper);
        assert!(
            panel(now, json!([row, row]))
                .check_helper(helper, now)
                .is_none()
        );
        assert!(panel(now, json!([])).check_helper(helper, now).is_none());
    }
}

#[test]
fn helper_results_refresh_model_options_once_without_trusting_descriptions_or_changing_route() {
    let now = Instant::now();
    for helper in Helper::ALL {
        let mut accounts = panel(now, json!([config(helper)]));
        assert!(accounts.helper(helper) == Some(Connection::Unchecked));
        let mut previous = Value::Null;
        for (state, want) in [
            ("service_ready", Connection::Listed),
            ("unavailable", Connection::Unavailable),
            ("unchecked", Connection::Unchecked),
        ] {
            let request = accounts.check_helper(helper, now).unwrap();
            assert!(accounts.check_helper(helper, now).is_none());
            assert!(accounts.reload(now).is_none());
            assert_ne!(request["request_id"], previous);
            previous = request["request_id"].clone();
            assert_eq!(
                request,
                json!({"type":"cloud:provider:check","provider":helper.id(),
                "request_id":previous,"check_desktop":true})
            );
            let response = reply(&request, state);
            for (key, value) in [
                ("provider", json!("custom-ollama")),
                ("request_id", json!(nonce())),
            ] {
                let mut stale = response.clone();
                stale[key] = value;
                if let Some(parsed) = parse(stale, now) {
                    accounts.receive(parsed, now);
                }
                assert!(matches!(accounts.stage, Stage::CheckingHelper { .. }));
                assert!(!accounts.take_model_refresh());
            }
            assert!(
                accounts
                    .receive(parse(response.clone(), now).unwrap(), now)
                    .is_none()
            );
            assert!(accounts.helper(helper) == Some(want));
            assert!(accounts.notice.is_none_or(|s| !s.contains("private value")));
            assert!(accounts.take_model_refresh());
            accounts.receive(parse(response, now).unwrap(), now);
            assert!(!accounts.take_model_refresh());
        }
    }
}

#[test]
fn uncertain_helper_outcomes_never_restart_discovery_or_accept_late_replies() {
    let now = Instant::now();
    for failed in [false, true] {
        let mut accounts = panel(now, json!([config(Helper::Ollama)]));
        let cmd = accounts.check_helper(Helper::Ollama, now).unwrap();
        for state in ["ready", "signed_in", "running"] {
            assert!(parse(reply(&cmd, state), now).is_none());
        }
        let mut missing = reply(&cmd, "service_ready");
        missing["connection"]["checked_at"] = json!(0);
        assert!(parse(missing, now).is_none());
        if failed {
            assert!(accounts.failed(&cmd));
        } else {
            assert!(accounts.tick(now + CHECK).is_none());
        }
        assert!(matches!(accounts.stage, Stage::Uncertain));
        assert!(accounts.check_helper(Helper::Ollama, now).is_none());
        let passive = accounts.reload(now).unwrap();
        assert_eq!(passive["type"], "config:get");
        assert_ne!(passive["request_id"], cmd["request_id"]);
        accounts.receive(parse(reply(&cmd, "service_ready"), now).unwrap(), now);
        assert!(accounts.helper(Helper::Ollama).is_none());
        assert!(!accounts.take_model_refresh());
    }
}

#[test]
fn cloud_tags_keep_their_exact_provider_and_host_selectability() {
    let choices = crate::models::catalog(&json!({"providers":[{
        "id":"ollama","name":"Ollama Desktop Cloud","mode":"cloud","configured":true,
        "models":[{"id":"gemma4:31b-cloud"},{"id":"other-cloud","selectable":false}]
    }]}));
    let (_, msg) = choices[0]
        .request("chat-a", crate::models::Pick::Session, "")
        .unwrap();
    assert_eq!(msg["provider"], "ollama");
    assert_eq!(msg["model"], "gemma4:31b-cloud");
    assert_eq!(msg["id"], "chat-a");
    assert!(
        choices[1]
            .request("chat-a", crate::models::Pick::Session, "")
            .is_none()
    );
}

#[test]
fn desktop_helpers_do_not_share_endpoints_or_accept_each_others_replies() {
    let now = Instant::now();
    let mut hermes = config(Helper::Hermes);
    let mut ollama = config(Helper::Ollama);
    std::mem::swap(&mut hermes["base_url"], &mut ollama["base_url"]);
    let swapped = panel(now, json!([ollama, hermes]));
    assert!(swapped.helper(Helper::Ollama).is_none());
    assert!(swapped.helper(Helper::Hermes).is_none());
    let mut accounts = panel(now, json!([config(Helper::Ollama), config(Helper::Hermes)]));
    let cmd = accounts.check_helper(Helper::Hermes, now).unwrap();
    assert_eq!(cmd["provider"], "hermes");
    assert!(accounts.check_helper(Helper::Ollama, now).is_none());
    let mut stale = reply(&cmd, "service_ready");
    stale["provider"] = "ollama".into();
    accounts.receive(parse(stale, now).unwrap(), now);
    assert!(!accounts.take_model_refresh());
    assert!(matches!(
        accounts.stage,
        Stage::CheckingHelper {
            helper: Helper::Hermes,
            ..
        }
    ));
    accounts.receive(parse(reply(&cmd, "service_ready"), now).unwrap(), now);
    assert!(accounts.take_model_refresh());
    assert!(accounts.helper(Helper::Ollama) == Some(Connection::Unchecked));
    assert!(accounts.helper(Helper::Hermes) == Some(Connection::Listed));
}

#[test]
fn hermes_uses_only_the_exact_selected_case_and_variant() {
    use crate::models::Pick;
    let catalog = crate::models::catalog(&json!({"providers":[{
        "id":"hermes","name":"Hermes Agent (Nous OAuth)","mode":"cloud","configured":true,
        "models":[
            {"id":"meituan/longcat-2.5:free","label":"Longcat"},
            {"id":"Meituan/LongCat-2.5:free","label":"Longcat"},
            {"id":"meituan/longcat-2.5:paid","label":"Longcat","selectable":false}
        ]
    },{
        "id":"nous","name":"Nous","mode":"cloud","configured":true,
        "models":[{"id":"meituan/longcat-2.5:free","label":"Longcat"}]
    }]}));
    assert_eq!(catalog.len(), 4);
    for (idx, model) in ["meituan/longcat-2.5:free", "Meituan/LongCat-2.5:free"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(catalog[idx].label, model);
        for pick in [Pick::Session, Pick::Default] {
            let (pending, msg) = catalog[idx].request("session", pick, "").unwrap();
            assert_eq!(msg["provider"], "hermes");
            assert_eq!(msg["model"], model);
            assert!(pending.target.matches(&msg));
            assert!(!catalog[1 - idx].key.matches(&msg));
            assert!(!catalog[2].key.matches(&msg));
            assert!(!catalog[3].key.matches(&msg));
        }
    }
    assert!(catalog[2].request("session", Pick::Session, "").is_none());
}

fn keyed() -> Value {
    let mut row = config(Helper::LmStudio);
    row["credential_count"] = json!(1);
    row["api_key_configured"] = true.into();
    row["auth_methods"] = json!(["api_key"]);
    row
}

#[test]
fn lm_studio_checks_never_fall_back_to_an_unreviewed_key() {
    let now = Instant::now();
    let helper = Helper::LmStudio;
    for methods in [json!([]), json!(["api_key"])] {
        let mut row = config(helper);
        row["auth_methods"] = methods;
        let mut accounts = with_revision(now, json!([row]), json!(8));
        assert!(!accounts.uses_saved_key(helper));
        let cmd = accounts.check_helper(helper, now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"cloud:provider:check","request_id":cmd["request_id"],
            "provider":"lmstudio","check_desktop":true})
        );
    }
    for (name, value) in [
        ("credential_count", json!(0)),
        ("credential_count", json!("1")),
        ("api_key_configured", json!(false)),
        ("api_key_configured", Value::Null),
        ("auth_methods", json!([])),
        ("auth_methods", json!("api_key")),
        ("auth_methods", json!(["api_key", "oauth"])),
        ("auth_methods", json!(["api_key", "api_key"])),
        ("desktop_check", json!(false)),
        ("base_url", json!("http://127.0.0.1:1234/v1/")),
        ("base_url", json!("http://localhost:1234/v1")),
        ("base_url", json!(Helper::Hermes.endpoint())),
        ("name", json!("hermes")),
    ] {
        let mut row = keyed();
        row[name] = value;
        let mut accounts = with_revision(now, json!([row]), json!(13));
        for provider in Helper::ALL {
            assert!(accounts.check_helper(provider, now).is_none(), "{name}");
            assert!(accounts.confirm_lm_studio(now).is_none());
            assert!(matches!(accounts.stage, Stage::Ready));
        }
    }
    for revision in [json!(-1), json!("1"), json!(true), json!(0.0), Value::Null] {
        let mut accounts = with_revision(now, json!([keyed()]), revision);
        assert!(accounts.check_helper(helper, now).is_none());
        assert!(accounts.confirm_lm_studio(now).is_none());
    }
    for field in ["credential_count", "api_key_configured", "auth_methods"] {
        let mut row = config(helper);
        row.as_object_mut().unwrap().remove(field);
        let mut accounts = with_revision(now, json!([row]), json!(0));
        assert!(accounts.check_helper(helper, now).is_none());
        assert!(accounts.confirm_lm_studio(now).is_none());
    }
}

#[test]
fn a_saved_lm_studio_key_requires_fresh_consent_for_each_exact_revision() {
    let now = Instant::now();
    let helper = Helper::LmStudio;
    for revision in [0, 17, u64::MAX] {
        let mut accounts = with_revision(
            now,
            json!([keyed(), config(Helper::Ollama)]),
            json!(revision),
        );
        assert!(accounts.uses_saved_key(helper));
        assert!(accounts.confirm_lm_studio(now).is_none());
        assert!(accounts.check_helper(helper, now).is_none());
        assert!(matches!(accounts.stage, Stage::ReviewLmStudio { .. }));
        assert!(accounts.check_helper(Helper::Ollama, now).is_none());
        assert!(accounts.confirm(now).is_none());
        assert!(accounts.cancel(now).is_none());
        assert!(accounts.confirm_lm_studio(now).is_none());
        let mut last = Value::Null;
        for status in ["service_ready", "unavailable"] {
            assert!(accounts.check_helper(helper, now).is_none());
            let cmd = accounts.confirm_lm_studio(now).unwrap();
            assert_ne!(cmd["request_id"], last);
            last = cmd["request_id"].clone();
            assert_eq!(
                cmd,
                json!({"type":"cloud:provider:check","request_id":last,
                "provider":"lmstudio","check_desktop":true,"use_saved_key":true,"expected_revision":revision})
            );
            assert!(accounts.confirm_lm_studio(now).is_none());
            assert!(accounts.check_helper(helper, now).is_none());
            let mut foreign = reply(&cmd, status);
            foreign["provider"] = json!("hermes");
            accounts.receive(parse(foreign, now).unwrap(), now);
            assert!(!accounts.take_model_refresh());
            accounts.receive(parse(reply(&cmd, status), now).unwrap(), now);
            assert!(accounts.take_model_refresh());
            assert!(accounts.uses_saved_key(helper));
            assert!(!accounts.uses_saved_key(Helper::Ollama));
            assert!(accounts.confirm_lm_studio(now).is_none());
        }
    }
}

#[test]
fn expired_or_superseded_lm_studio_review_can_only_refresh_public_settings() {
    let now = Instant::now();
    let helper = Helper::LmStudio;
    let expired = now + Duration::from_secs(120);
    for case in 0..4 {
        let mut accounts = with_revision(now, json!([keyed()]), json!(0));
        assert!(accounts.check_helper(helper, now).is_none());
        let command = match case {
            0 => accounts.tick(expired),
            1 => accounts.confirm_lm_studio(expired),
            2 => {
                accounts.helpers[helper as usize]
                    .as_mut()
                    .unwrap()
                    .key_revision = Some(11);
                accounts.confirm_lm_studio(now)
            }
            _ => {
                let submitted = accounts.confirm_lm_studio(now).unwrap();
                assert!(accounts.failed(&submitted));
                accounts.receive(parse(reply(&submitted, "service_ready"), now).unwrap(), now);
                assert!(!accounts.take_model_refresh());
                accounts.reload(now)
            }
        }
        .unwrap();
        assert_eq!(command["type"], "config:get");
        assert!(accounts.confirm_lm_studio(now).is_none());
        assert!(accounts.check_helper(helper, now).is_none());
        assert!(!accounts.uses_saved_key(helper));
    }
}
