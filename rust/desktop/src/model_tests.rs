use super::*;
use crate::deck::Deck;

fn options() -> Value {
    json!({
        "providers":[
        {"id":"go","mode":"cloud","name":"OpenCode Go","models":[
            {"id":"kimi-k3.1-pro","label":"Kimi K3.1 Pro","reasoning_efforts":["low","high","max"],"default_reasoning_effort":"max"},
            {"id":"alpha","reasoning_toggle":true,"reasoning_default_enabled":true},
            {"id":"beta","reasoning_supported":true},
            {"id":"delta","reasoning_mandatory":true,"reasoning_toggle":true},
            {"id":"retired","selectable":false,"detail":"Removed"}
        ]},
        {"id":"portal","name":"Nous Portal","mode":"cloud","models":[
            {"id":"kimi-k3.1-pro"},{"id":"kimi-k3.1-pro"},{"id":"kimi"},{"id":"日本語"}
        ]},
        {"id":"local","mode":"local","models":[{"id":"loaded.gguf"},{"id":"other.gguf"}]}
        ]
    })
}

#[test]
fn provider_and_model_identifiers_survive_sort_filter_and_search() {
    let source = options();
    let entries = catalog(&source);
    assert_eq!(entries.len(), 10);
    let mut prefs = Preferences::default();
    prefs.toggle(&entries[0].key);
    prefs.remember(entries[5].key.clone());
    let current = json!({"mode":"cloud","provider":"go","model":"alpha"});
    let results = |term, filter| prefs.results(&entries, term, &filter, &current);
    assert_eq!(&results("", Filter::All)[..3], [1, 0, 5]);
    assert_eq!(results("", Filter::Favorites), [0]);
    assert_eq!(results("", Filter::Recent), [5]);
    assert_eq!(results("KIMI", Filter::Provider("portal".into())), [6, 5]);
    assert_eq!(results("go K3.1  Pro", Filter::All), [0]);
    assert_eq!(results("  kimi-K31 ", Filter::All), [0, 5]);
    assert_eq!(results("  日本   portal ", Filter::All), [7]);
    assert!(results("unknown", Filter::All).is_empty());
}

#[test]
fn ranking_finds_last_model_in_a_large_catalog() {
    let rows = (0..500)
        .map(|i| json!({"id":format!("test-{i}")}))
        .collect::<Vec<_>>();
    let entries = catalog(&json!({"providers":[{"id":"openrouter","mode":"cloud","models":rows}]}));
    let prefs = Preferences::default();
    assert_eq!(
        prefs.results(&entries, "openrouter Test.499", &Filter::All, &Value::Null),
        [499]
    );
    assert_eq!(
        prefs.results(&entries, "test-49", &Filter::All, &Value::Null)[0],
        49
    );
}

#[test]
fn favorites_and_bounded_recents_survive_only_in_the_selected_profile() {
    let base = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut prefs = Preferences::default();
    let mut key = catalog(&options())[0].key.clone();
    for n in 0..32 {
        key.model = format!("model-{n}");
        prefs.remember(key.clone());
    }
    prefs.remember(key.clone());
    prefs.toggle(&key);
    prefs.save(base.path()).unwrap();
    let mut loaded = Preferences::load(base.path());
    assert_eq!(loaded.recent.len(), RECENT);
    assert_eq!(loaded.recent[1].model, "model-30");
    assert!(loaded.favorites.contains(&key));
    loaded.toggle(&key);
    assert!(loaded.favorites.is_empty());
    assert!(Preferences::load(other.path()).recent.is_empty());
    fs::write(base.path().join(PICKER), "bad data").unwrap();
    assert!(Preferences::load(base.path()).recent.is_empty());
}

#[test]
fn send_only_advertised_reasoning_fields_and_explicit_false() {
    let entries = catalog(&options());
    let request = |idx: usize, choice| {
        entries[idx]
            .request("owner", choice, "")
            .map(|(_, cmd)| cmd)
    };
    let cmd = request(0, Pick::Effort("high".into())).unwrap();
    assert_eq!(cmd["reasoning_effort"], "high");
    assert!(cmd.get("reasoning_enabled").is_none());
    assert!(request(0, Pick::Toggle(false)).is_none());
    assert!(request(0, Pick::Effort("medium".into())).is_none());
    for value in [true, false] {
        let cmd = request(1, Pick::Toggle(value)).unwrap();
        assert_eq!(cmd["reasoning_enabled"], value);
        assert!(cmd.get("reasoning_effort").is_none());
    }
    assert_eq!(entries[2].managed, Some("Managed"));
    assert_eq!(entries[3].managed, Some("Always on"));
    assert!(request(3, Pick::Toggle(false)).is_none());
    assert!(request(4, Pick::Session).is_none());
    assert_eq!(entries[4].disabled_reason.as_deref(), Some("Removed"));
    assert!(request(4, Pick::Default).is_none());
}

fn loaded() -> Deck {
    let mut deck = Deck::default();
    deck.online(1);
    deck.active = "first".into();
    let msg = json!({"type":"chat:session","session":{"id":"first","messages":[],
        "model_route":{"mode":"cloud","provider":"go","model":"alpha"}}});
    let refresh = deck.ingest(msg);
    respond(&mut deck, &refresh[0]);
    assert!(deck.ready());
    deck
}

fn respond(deck: &mut Deck, request: &Value) {
    deck.ingest(model_list(request));
}

fn model_list(request: &Value) -> Value {
    let mut rows = options();
    rows["type"] = json!("model:options");
    rows["session_id"] = json!("first");
    rows["request_id"] = request["request_id"].clone();
    rows["current"] = json!({"mode":"cloud","provider":"go","model":"alpha"});
    rows["default"] = rows["current"].clone();
    rows["local_model"] = json!("loaded.gguf");
    rows
}

#[test]
fn refreshing_models_blocks_cached_choices_through_failure_and_late_replies() {
    let mut deck = loaded();
    let route = deck.current().unwrap().route.clone();
    let request = deck.refresh_models();
    assert!(deck.select(8, Pick::Default).is_none());
    assert!(deck.select(0, Pick::Session).is_none());
    deck.ingest(json!({"type":"model:options:error","session_id":"first",
        "request_id":request["request_id"],"error":"unknown_session"}));
    respond(&mut deck, &request);
    assert!(!deck.catalog_loaded && deck.select(1, Pick::Toggle(true)).is_none());
    assert_eq!(deck.current().unwrap().route, route);
    let retry = deck.refresh_models();
    assert_ne!(retry["request_id"], request["request_id"]);
    respond(&mut deck, &retry);
    assert!(deck.catalog_loaded && deck.select(8, Pick::Default).is_some());
}

#[test]
fn new_chat_selection_never_changes_the_current_chat_or_recent_history() {
    let mut deck = loaded();
    let cmd = deck.select(0, Pick::Default).unwrap();
    assert_eq!(cmd["type"], "mode:set");
    assert_eq!(cmd["scope"], "default");
    assert_eq!(cmd["provider"], "go");
    assert_eq!(cmd["model"], "kimi-k3.1-pro");
    assert!(
        cmd.get("id").is_none()
            && cmd.get("session_id").is_none()
            && cmd.get("reasoning_effort").is_none()
    );
    assert!(deck.select(1, Pick::Toggle(true)).is_none());
    let target = json!({"mode":"cloud","provider":"go","model":"kimi-k3.1-pro"});
    let mut ack = json!({"type":"mode:ack","status":"applied","request_id":"old","route":target});
    assert!(deck.ingest(ack.clone()).is_empty());
    ack["request_id"] = cmd["request_id"].clone();
    ack["type"] = json!("session:settings:ack");
    ack["operation"] = json!("mode:set");
    ack["session_id"] = json!("first");
    assert!(deck.ingest(ack.clone()).is_empty());
    assert!(!deck.ready());
    ack["type"] = json!("mode:ack");
    ack.as_object_mut().unwrap().remove("session_id");
    let refresh = deck.ingest(ack.clone());
    assert_eq!(refresh[0]["type"], "model:options");
    assert_eq!(deck.default_model, target);
    assert_eq!(deck.current().unwrap().route["model"], "alpha");
    assert!(deck.applied.is_none() && deck.ready());
    assert!(deck.ingest(ack).is_empty());
}

#[test]
fn only_a_guarded_local_default_echoes_the_reviewed_model() {
    let mut deck = loaded();
    let request = deck.refresh_models();
    let mut rows = model_list(&request);
    rows["local_default_guard"] = json!(true);
    deck.ingest(rows);
    for (index, pick) in [(8, Pick::Session), (1, Pick::Default)] {
        let command = deck.select(index, pick).unwrap();
        assert!(command.get("expected_local_model").is_none());
        assert!(command["model"].is_string());
        deck.failed_send(&command);
    }
    assert!(deck.select(9, Pick::Default).is_none());
    let command = deck.select(8, Pick::Default).unwrap();
    assert_eq!(
        command,
        json!({"type":"mode:set","scope":"default","mode":"local",
        "request_id":command["request_id"],"expected_local_model":"loaded.gguf"})
    );
    let refresh = deck.ingest(json!({"type":"mode:ack","request_id":command["request_id"],
        "status":"rejected","code":"local_model_changed","error":"The loaded model changed."}));
    assert_eq!(deck.notice, "The loaded model changed.");
    assert_eq!(deck.default_model["model"], "alpha");
    assert_eq!(deck.current().unwrap().route["model"], "alpha");
    assert!(refresh.iter().all(|msg| msg["type"] != "mode:set"));
    assert!(deck.select(8, Pick::Default).is_none());
    let mut updated = model_list(&refresh[0]);
    updated["local_model"] = json!("other.gguf");
    updated["local_default_guard"] = json!(true);
    deck.ingest(updated);
    assert!(deck.select(8, Pick::Default).is_none());
    let next = deck.select(9, Pick::Default).unwrap();
    assert_eq!(next["expected_local_model"], "other.gguf");
    assert_ne!(next["request_id"], command["request_id"]);
}

#[test]
fn only_loaded_local_model_can_become_the_default_and_rejections_allow_retry() {
    let mut deck = loaded();
    assert!(deck.select(9, Pick::Default).is_none());
    let cmd = deck.select(8, Pick::Default).unwrap();
    assert_eq!(cmd["mode"], "local");
    assert!(cmd.get("expected_local_model").is_none());
    assert!(cmd.get("model").is_none() && cmd.get("provider").is_none());
    let refresh = deck.ingest(json!({"type":"mode:ack","status":"rejected","error":"Engine unavailable","request_id":cmd["request_id"]}));
    assert_eq!(deck.notice, "Engine unavailable");
    assert_eq!(deck.default_model["model"], "alpha");
    assert!(deck.select(8, Pick::Default).is_none());
    respond(&mut deck, &refresh[0]);
    let next = deck.select(8, Pick::Default).unwrap();
    deck.failed_send(&cmd);
    assert!(!deck.ready());
    deck.failed_send(&next);
    assert!(deck.ready());
    let latest = deck.select(8, Pick::Default).unwrap();
    deck.setting.as_mut().unwrap().sent = Instant::now() - std::time::Duration::from_secs(20);
    assert_eq!(deck.expire().unwrap()["type"], "chat:session:get");
    assert!(deck.ingest(json!({"type":"mode:ack","request_id":latest["request_id"],"status":"applied","route":{"mode":"local","model":"loaded.gguf"}})).is_empty());
    assert_eq!(deck.default_model["model"], "alpha");
}

#[test]
fn only_a_matching_chat_ack_updates_the_switch_and_recents() {
    let mut deck = loaded();
    let target = deck.catalog[1].key.clone();
    let cmd = deck.select(1, Pick::Toggle(false)).unwrap();
    let mut ack = json!({"type":"session:settings:ack","operation":"mode:set","session_id":"other","request_id":cmd["request_id"],"status":"applied",
        "route":{"mode":"cloud","provider":"go","model":"alpha","reasoning_enabled":false}});
    assert!(deck.ingest(ack.clone()).is_empty());
    assert!(deck.applied.is_none());
    ack["session_id"] = json!("first");
    deck.ingest(ack.clone());
    assert_eq!(deck.applied.take(), Some(target));
    assert_eq!(
        deck.current().unwrap().model_label(),
        "alpha · Reasoning off"
    );
    assert!(deck.ingest(ack).is_empty());
    assert!(deck.applied.is_none());
}

#[test]
fn reselecting_the_active_model_preserves_reasoning_and_does_not_send_on_reconnect() {
    let mut deck = loaded();
    deck.chats.get_mut("first").unwrap().route["reasoning_enabled"] = json!(false);
    let cmd = deck.select(1, Pick::Session).unwrap();
    assert_eq!(cmd["reasoning_enabled"], false);
    deck.offline();
    assert!(deck.applied.is_none());
    assert!(deck.notice.contains("interrupted"));
    assert_eq!(deck.online(2), json!({"type":"chat:sessions"}));
    let reply = json!({"type":"session:settings:ack","status":"applied","operation":"mode:set","session_id":"first","request_id":cmd["request_id"],
        "route":{"model":"alpha","provider":"go","mode":"cloud","reasoning_enabled":true}});
    assert!(deck.ingest(reply).is_empty());
    assert_eq!(deck.current().unwrap().route["reasoning_enabled"], false);
}

#[test]
fn a_reply_for_the_same_model_on_a_different_provider_is_not_a_confirmed_choice() {
    let mut deck = loaded();
    let cmd = deck.select(0, Pick::Session).unwrap();
    let reply = json!({"type":"session:settings:ack","status":"applied","operation":"mode:set","session_id":"first","request_id":cmd["request_id"],
        "route":{"mode":"cloud","provider":"portal","model":"kimi-k3.1-pro"}});
    let refresh = deck.ingest(reply);
    assert!(deck.applied.is_none());
    assert!(!deck.notice.is_empty());
    assert_eq!(deck.current().unwrap().route["model"], "alpha");
    assert_eq!(refresh[0]["type"], "model:options");
}

#[test]
fn session_choices_wait_for_history_and_local_startup() {
    for (index, pick, seconds) in [
        (0, Pick::Session, 150),
        (9, Pick::Session, 330),
        (0, Pick::Default, 15),
        (8, Pick::Default, 15),
    ] {
        let mut deck = loaded();
        let command = deck.select(index, pick).unwrap();
        let change = deck.setting.as_mut().unwrap();
        let deadline = change.sent + Duration::from_secs(seconds);
        assert!(!change.expired(deadline - Duration::from_secs(1)));
        assert!(change.expired(deadline));
        change.sent -= Duration::from_secs(seconds);
        assert_eq!(
            deck.expire(),
            Some(json!({"type":"chat:session:get","id":"first"}))
        );
        assert!(deck.expire().is_none());
        assert!(
            deck.ingest(json!({"type":"session:settings:ack","operation":"mode:set",
            "session_id":"first","status":"applied","request_id":command["request_id"],
            "route":{"mode":"cloud","provider":"go","model":"kimi-k3.1-pro"},
            "context_compacted":true}))
                .is_empty()
        );
        assert!(deck.applied.is_none());
        assert_eq!(deck.current().unwrap().route["model"], "alpha");
    }
}

#[test]
fn prepared_model_switch_preserves_transcript_and_refreshes_only_its_meter() {
    let mut deck = loaded();
    let refresh = deck.ingest(json!({"type":"chat:session","session":{"id":"first",
        "messages":[{"role":"user","text":"What about 東京?"},{"role":"assistant","text":"Original reply"}],
        "model_route":{"mode":"cloud","provider":"go","model":"alpha"}}}));
    deck.chats.get_mut("first").unwrap().draft = "Next question".into();
    assert!(deck.select(0, Pick::Session).is_none());
    respond(&mut deck, &refresh[0]);
    let target = deck.catalog[0].key.clone();
    let cmd = deck.select(0, Pick::Session).unwrap();
    deck.setting.as_mut().unwrap().sent -= Duration::from_secs(121);
    assert!(deck.expire().is_none());
    assert!(deck.select(1, Pick::Session).is_none() && deck.submit().is_none());
    let mut ack = json!({"type":"session:settings:ack","operation":"mode:set",
        "request_id":cmd["request_id"],"session_id":"other","status":"applied",
        "route":{"mode":"cloud","provider":"go","model":"kimi-k3.1-pro"},"context_compacted":true});
    assert!(deck.ingest(ack.clone()).is_empty());
    assert!(!deck.ready() && deck.current().unwrap().notice.is_empty());
    ack["session_id"] = json!("first");
    let refresh = deck.ingest(ack.clone());
    assert!(deck.ready() && deck.ingest(ack).is_empty());
    assert_eq!(deck.applied.take(), Some(target));
    assert!(refresh.iter().all(|item| item["type"] != "mode:set"));
    let meter = refresh
        .iter()
        .find(|item| item["type"] == "chat:context")
        .unwrap();
    assert_eq!(meter["id"], "first");
    let mut usage = json!({"type":"chat:context","session_id":"first","model":"kimi-k3.1-pro",
        "provider":"go","route":"cloud","measurement":"estimated_projection",
        "used_tokens":271,"captured_at":8});
    deck.ingest(usage.clone());
    assert_eq!(deck.current().unwrap().usage.projection, Some(271));
    usage["model"] = json!("alpha");
    usage["used_tokens"] = json!(8580);
    deck.ingest(usage);
    let chat = deck.current().unwrap();
    assert_eq!(chat.usage.projection, Some(271));
    assert_eq!(chat.lines[0].text, "What about 東京?");
    assert_eq!(chat.lines[1].text, "Original reply");
    assert_eq!(chat.draft, "Next question");
    assert!(chat.notice.contains("summarized"));
}

#[test]
fn a_chat_that_cannot_fit_keeps_its_model_without_resubmission() {
    let mut deck = loaded();
    let cmd = deck.select(9, Pick::Session).unwrap();
    deck.setting.as_mut().unwrap().sent -= Duration::from_secs(301);
    assert!(deck.expire().is_none());
    let error = "Keep the current model or choose a larger context window.";
    let ack = json!({"type":"session:settings:ack","operation":"mode:set",
        "request_id":cmd["request_id"],"session_id":"first","status":"rejected",
        "code":"context_compaction_failed","error":error});
    let refresh = deck.ingest(ack.clone());
    assert!(deck.ready() && deck.applied.is_none());
    assert_eq!(deck.notice, error);
    assert_eq!(deck.current().unwrap().route["model"], "alpha");
    assert!(
        refresh
            .iter()
            .all(|item| item["type"] != "mode:set" && item["type"] != "chat")
    );
    assert!(deck.ingest(ack).is_empty());
}

#[test]
fn losing_the_owner_during_preparation_releases_the_new_chat() {
    let mut deck = loaded();
    let cmd = deck.select(0, Pick::Session).unwrap();
    let next =
        deck.ingest(json!({"type":"chat:sessions","active_id":"second","items":[{"id":"second"}]}));
    assert_eq!(next, [json!({"type":"chat:session:get","id":"second"})]);
    assert!(deck.setting.is_none() && deck.catalog.is_empty());
    deck.ingest(json!({"type":"chat:session","session":{"id":"second","messages":[]}}));
    assert!(deck.ready());
    let ack = json!({"type":"session:settings:ack","operation":"mode:set",
        "request_id":cmd["request_id"],"session_id":"first","status":"rejected",
        "code":"context_compaction_failed","error":"Old model"});
    assert!(deck.ingest(ack).is_empty() && deck.notice.is_empty());
}

fn bound_options(provider: &str, binding: &str) -> Value {
    json!({"providers":[{"id":provider,"mode":"cloud","configured":true,"account_binding":binding,"models":[{"id":"A","reasoning_efforts":["low","high"]},{"id":"B","reasoning_toggle":true}]}]})
}

#[test]
fn editing_effort_on_a_current_account_does_not_authorize_switching_to_another() {
    for provider in ["chatgpt", "xai"] {
        let mut deck = loaded();
        let binding = "9b".repeat(32);
        let mut options = bound_options(provider, &binding);
        let current =
            json!({"mode":"cloud","provider":provider,"model":"A","reasoning_effort":"low"});
        options["type"] = "model:options".into();
        options["current"] = current.clone();
        options["session_id"] = "first".into();
        options["request_id"] = deck.refresh_models()["request_id"].clone();
        deck.ingest(options);
        let cmd = deck.select(0, Pick::Effort("high".into())).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"reasoning:effort:set","scope":"session","id":"first",
            "request_id":cmd["request_id"],"effort":"high","expected_account_binding":binding})
        );
        let mut ack = json!({"type":"session:settings:ack","operation":"mode:set","status":"rejected",
            "error":"unsupported_reasoning_effort","request_id":cmd["request_id"],"session_id":"first"});
        deck.ingest(ack.clone());
        assert!(!deck.ready());
        ack["operation"] = cmd["type"].clone();
        let refresh = deck.ingest(ack);
        assert_eq!(deck.current().unwrap().route, current);
        assert!(
            refresh
                .iter()
                .any(|request| request["type"] == "model:options")
        );
        let mut deck = loaded();
        deck.catalog = catalog(&bound_options(provider, &binding));
        deck.chats.get_mut("first").unwrap().route = current;
        let choice = deck.select(0, Pick::Session).unwrap();
        assert_eq!(choice["type"], "mode:set");
        assert_eq!(choice["expected_account_binding"], binding);
    }
}

#[test]
fn session_choices_bind_the_reviewed_subscription_without_persisting_it() {
    let token = "5b".repeat(32);
    for id in [
        "openai-codex",
        "opencode-go-workspace",
        "google-antigravity-native",
        "minimax-oauth",
        "minimax-oauth-cn",
    ] {
        assert!(catalog(&bound_options(id, &token)).is_empty());
    }
    {
        let id = "chatgpt";
        let frame = bound_options(id, &token);
        let rows = catalog(&frame);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].access(), Some("ChatGPT plan"));
        assert_eq!(rows[0].provider_name, "ChatGPT plan");
        for (slot, pick) in [
            (0, Pick::Session),
            (0, Pick::Effort("high".into())),
            (1, Pick::Toggle(true)),
        ] {
            let (choice, cmd) = rows[slot].request("chat", pick, "").unwrap();
            assert_eq!(cmd["scope"], "session");
            assert_eq!(cmd["id"], "chat");
            assert_eq!(cmd["provider"], id);
            assert_eq!(cmd["expected_account_binding"], token);
            assert!(
                !serde_json::to_string(&choice.target)
                    .unwrap()
                    .contains(&token)
            );
            assert!(rows[slot].request("chat", Pick::Default, "").is_none());
        }
        let mut changed = frame.clone();
        changed["providers"][0]["account_binding"] = "c".repeat(64).into();
        let latest = catalog(&changed);
        assert_ne!(rows[0].account_binding, latest[0].account_binding);
        assert_eq!(rows[0].key, latest[0].key);
        let mut prefs = Preferences::default();
        prefs.remember(rows[0].key.clone());
        prefs.toggle(&rows[0].key);
        let dir = tempfile::tempdir().unwrap();
        prefs.save(dir.path()).unwrap();
        let saved = std::fs::read_to_string(dir.path().join(PICKER)).unwrap();
        assert!(
            saved.contains(id) && !saved.contains(&token) && !saved.contains("account_binding")
        );
    }
    let normal = catalog(&bound_options("ordinary", &token));
    assert!(
        normal[0]
            .request("chat", Pick::Default, "")
            .unwrap()
            .1
            .get("expected_account_binding")
            .is_none()
    );
}

#[test]
fn reviewed_xai_key_after_disconnect_is_bound_to_the_chat_and_labeled_as_paid_api() {
    let token = "a3".repeat(32);
    let options = bound_options("xai", &token);
    let rows = catalog(&options);
    assert_eq!(rows[0].access(), Some("API key"));
    assert_eq!(rows[0].provider_name, "xAI API");
    assert!(rows[0].request("chat", Pick::Default, "").is_none());
    let (_, req) = rows[0].request("chat", Pick::Session, "").unwrap();
    assert_eq!(req["expected_account_binding"], token);
    assert!(catalog(&bound_options("xai", "malformed")).is_empty());
}

#[test]
fn missing_duplicate_or_malformed_subscription_authority_is_not_selectable() {
    for id in [
        "chatgpt",
        "opencode-go-workspace",
        "google-antigravity-native",
    ] {
        for invalid in [
            "".into(),
            "5".repeat(63),
            "A".repeat(64),
            "0".repeat(65),
            "z".repeat(64),
        ] {
            assert!(catalog(&bound_options(id, &invalid)).is_empty());
        }
        let frame = bound_options(id, &"a".repeat(64));
        let mut changed = frame.clone();
        changed["providers"][0]
            .as_object_mut()
            .unwrap()
            .remove("account_binding");
        assert!(catalog(&changed).is_empty());
        let mut changed = frame.clone();
        changed["providers"][0]["mode"] = "local".into();
        assert!(catalog(&changed).is_empty());
        let mut changed = frame.clone();
        changed["providers"]
            .as_array_mut()
            .unwrap()
            .push(frame["providers"][0].clone());
        assert!(catalog(&changed).is_empty());
    }
}
