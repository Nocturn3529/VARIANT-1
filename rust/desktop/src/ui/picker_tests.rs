use super::*;
use serde_json::json;
use std::collections::HashMap;

fn input_at(hit: Option<Pos2>, width: f32) -> RawInput {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 450.))),
        ..RawInput::default()
    };
    if let Some(pos) = hit {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    input
}

fn frame(
    ctx: &Context,
    picker: &mut Picker,
    deck: &Deck,
    hit: Option<Pos2>,
    width: f32,
) -> (HashMap<String, Pos2>, Option<(usize, Pick)>) {
    let input = input_at(hit, width);
    let profile = tempfile::tempdir().unwrap();
    let mut pick = None;
    let mut output = ctx.run_ui(input, |ui| {
        if let Some(event) = picker.show(ui, deck, 410., profile.path(), None) {
            pick = Some(event);
        }
    });
    output.textures_delta.clear();
    let mut labels = HashMap::new();
    for clipped in output.shapes {
        if let Shape::Text(text) = clipped.shape {
            let center = text.visual_bounding_rect().center();
            if clipped.clip_rect.contains(center) {
                assert!(center.x >= 0. && center.x < width);
                labels.insert(text.galley.text().to_string(), center);
            }
        }
    }
    (labels, pick)
}

#[test]
fn go_hint_is_bound_to_the_current_catalog_and_only_opens_accounts() {
    let dir = tempfile::tempdir().unwrap();
    for width in [274., 580.] {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut app = Desktop::surface(
            Config::fixture(dir.path()),
            Link::disconnected(),
            logo(&ctx),
            false,
        );
        app.deck.online(1);
        app.deck.active = "here".into();
        let first = app
            .deck
            .ingest(json!({"type":"chat:session","session":{"id":"here","messages":[]}}));
        app.deck.chats.get_mut("here").unwrap().draft = "keep my draft".into();
        let options = |request: &Value| {
            json!({"type":"model:options","session_id":"here",
            "request_id":request["request_id"],"providers":[],"current":null,"go_listing_needed":true})
        };
        let request = app.deck.refresh_models();
        app.deck.ingest(options(&first[0]));
        assert!(!app.deck.go_listing_needed);
        app.deck.ingest(options(&request));
        assert!(needs_go_list(&app.deck));
        app.menu = true;
        app.models.open();
        let mut click = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(input_at(click, width), |ui| {
                assert!(app.model_choices(ui, 410.).is_none());
            });
            out.textures_delta.clear();
            if click.is_none() {
                assert!(!app.settings.open && app.accounts.is_none());
                click = out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == "List OpenCode Go models…" => {
                        let at = t.visual_bounding_rect().center();
                        assert!(s.clip_rect.contains(at), "{width} pt");
                        Some(at)
                    }
                    _ => None,
                });
                assert!(click.is_some());
            }
        }
        assert!(app.settings.accounts && app.settings.go_models && !app.menu);
        assert!(app.accounts.is_none() && app.deck.setting.is_none());
        assert_eq!(app.deck.current().unwrap().draft, "keep my draft");
        let next = app.deck.refresh_models();
        assert!(!needs_go_list(&app.deck));
        let mut missing = options(&next);
        missing.as_object_mut().unwrap().remove("go_listing_needed");
        app.deck.ingest(missing);
        assert!(!needs_go_list(&app.deck));
    }
}

#[test]
fn reload_in_the_picker_only_reads_the_current_chat_once() {
    let ctx = Context::default();
    let mut picker = Picker::default();
    let mut deck = Deck::default();
    deck.online(1);
    deck.active = "saved".into();
    let reads = deck.ingest(json!({"type":"chat:session","session":{"id":"saved","messages":[]}}));
    let mut frame = |deck: &mut Deck, hit| {
        let mut request = None;
        let mut output = ctx.run_ui(input_at(hit, 274.), |ui| {
            if let Some(read) = picker.list_status(ui, deck) {
                assert!(request.replace(read).is_none());
            }
        });
        output.textures_delta.clear();
        let button = output.shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == "Reload models" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        });
        (request, button)
    };
    assert_eq!(frame(&mut deck, None), (None, None));
    deck.failed_send(&reads[0]);
    let (none, position) = frame(&mut deck, None);
    assert!(none.is_none() && position.is_some());
    let request = frame(&mut deck, position).0.unwrap();
    assert_ne!(request["request_id"], reads[0]["request_id"]);
    assert_eq!(
        request,
        json!({"type":"model:options","id":"saved","request_id":request["request_id"]})
    );
    assert_eq!(frame(&mut deck, position), (None, None));
}

fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.catalog = crate::models::catalog(&json!({"providers":[{
        "id":"go","mode":"cloud","name":"OpenCode Go","models":[
           {"id":"Kimi","reasoning_efforts":["low","high","max"],"default_reasoning_effort":"max"},
           {"id":"Switch","reasoning_toggle":true},
           {"id":"Auto","reasoning_supported":true},
           {"id":"Required","reasoning_mandatory":true}
        ]
    }]}));
    deck
}

#[test]
fn provider_and_favorites_filters_work_in_both_layouts_without_selecting_a_model() {
    for (width, provider) in [(340., "Provider"), (580., "Providers")] {
        let ctx = Context::default();
        let mut picker = Picker::default();
        let deck = deck();
        picker.prefs.toggle(&deck.catalog[0].key);
        let (labels, _) = frame(&ctx, &mut picker, &deck, None, width);
        assert_eq!(labels.contains_key("All models"), width > 460.);
        let (_, chosen) = frame(&ctx, &mut picker, &deck, Some(labels[provider]), width);
        assert!(chosen.is_none() && matches!(picker.page, Page::Providers));
        let (providers, _) = frame(&ctx, &mut picker, &deck, None, width);
        let (_, chosen) = frame(
            &ctx,
            &mut picker,
            &deck,
            Some(providers["OpenCode Go"]),
            width,
        );
        assert!(chosen.is_none());
        assert_eq!(picker.group, Filter::Provider("go".into()));
        let (models, _) = frame(&ctx, &mut picker, &deck, None, width);
        let (_, chosen) = frame(&ctx, &mut picker, &deck, Some(models["Favorites"]), width);
        assert!(chosen.is_none() && picker.group == Filter::Favorites);
        let (saved, _) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(saved.contains_key("Kimi") && !saved.contains_key("Switch"));
    }
}

#[test]
fn clicking_reasoning_controls_selects_exactly_the_chosen_model_and_option() {
    for width in [274., 440., 580.] {
        for (label, option, index, expected) in [
            ("Effort", "High", 0, Pick::Effort("high".into())),
            ("Reasoning", "Off", 1, Pick::Toggle(false)),
        ] {
            let ctx = Context::default();
            let mut picker = Picker::default();
            let deck = deck();
            let (buttons, _) = frame(&ctx, &mut picker, &deck, None, width);
            assert!(buttons.contains_key("Managed") && buttons.contains_key("Always on"));
            let (_, picked) = frame(&ctx, &mut picker, &deck, Some(buttons[label]), width);
            assert!(picked.is_none());
            let (options, _) = frame(&ctx, &mut picker, &deck, None, width);
            let (_, picked) = frame(&ctx, &mut picker, &deck, Some(options[option]), width);
            assert!(picked == Some((index, expected)));
        }
    }
}

#[test]
fn displayed_entries_are_invalidated_when_the_catalog_disappears() {
    let mut deck = deck();
    let ctx = Context::default();
    let mut picker = Picker::default();
    let (before, _) = frame(&ctx, &mut picker, &deck, None, 420.);
    assert!(before.contains_key("Kimi"));
    deck.offline();
    let (after, pick) = frame(&ctx, &mut picker, &deck, None, 420.);
    assert!(after.contains_key("No configured models"));
    assert!(pick.is_none());
}

#[test]
fn compact_hermes_rows_show_the_model_variant_and_select_the_exact_id() {
    let mut deck = Deck::default();
    let prefix = "NousResearch/Hermes-4-405B-LongContext-Instruction-Variant";
    let free = format!("{prefix}:free");
    let paid = format!("{prefix}:paid");
    deck.catalog = crate::models::catalog(&json!({"providers":[{
        "id":"hermes","name":"Hermes Agent (Nous OAuth)","mode":"cloud","models":[
            {"id":free,"label":"Hermes","reasoning_toggle":true},
            {"id":paid,"label":"Hermes","reasoning_toggle":true}
        ]
    }]}));
    for width in [274., 440.] {
        for (tag, id) in [(":free", &free), (":paid", &paid)] {
            let ctx = Context::default();
            let mut picker = Picker::default();
            let (labels, _) = frame(&ctx, &mut picker, &deck, None, width);
            let position = labels
                .get(tag)
                .expect("Keep the Hermes variant visible at narrow widths");
            let (_, picked) = frame(&ctx, &mut picker, &deck, Some(*position), width);
            let (index, pick) = picked.unwrap();
            let (_, request) = deck.catalog[index].request("chat", pick, "").unwrap();
            assert_eq!(request["provider"], "hermes");
            assert_eq!(request["model"], *id);
        }
    }
}

#[test]
fn lm_studio_rows_keep_exact_quantization_and_instance_ids() {
    let mut deck = Deck::default();
    let prefix = "Org/Some-Long-Text-Model-Reasoning-Finetune-Extended-GGUF";
    let tags = ["@Q4_K_M:1", "@Q4_K_M:2", ":3"];
    let rows = tags.map(|tag| json!({"id":format!("{prefix}{tag}"),"label":"Local"}));
    deck.catalog = crate::models::catalog(&json!({"providers":[{
        "id":"lmstudio","name":"LM Studio","mode":"cloud","models":rows
    }]}));
    for width in [274., 440.] {
        for tag in tags {
            let ctx = Context::default();
            let mut picker = Picker::default();
            let (labels, _) = frame(&ctx, &mut picker, &deck, None, width);
            let (_, picked) = frame(&ctx, &mut picker, &deck, Some(labels[tag]), width);
            let (index, pick) = picked.unwrap();
            let (_, request) = deck.catalog[index].request("chat", pick, "").unwrap();
            assert_eq!(request["provider"], "lmstudio");
            assert_eq!(request["model"], format!("{prefix}{tag}"));
            assert!(request.get("use_saved_key").is_none());
        }
    }
}

#[test]
fn a_replaced_subscription_cannot_receive_a_click_from_an_old_reasoning_menu() {
    let ctx = Context::default();
    let mut picker = Picker::default();
    let mut d = Deck::default();
    let options = |value: &str| {
        crate::models::catalog(&json!({"providers":[{
            "id":"chatgpt","name":"ChatGPT","mode":"cloud","configured":true,
            "account_binding":value.repeat(64),
            "models":[{"id":"gpt-test","reasoning_efforts":["high","max"],"default_reasoning_effort":"max"}]
        }]}))
    };
    d.catalog = options("1");
    let (buttons, _) = frame(&ctx, &mut picker, &d, None, 440.);
    let (_, pick) = frame(&ctx, &mut picker, &d, Some(buttons["Effort"]), 440.);
    assert!(pick.is_none());
    let (reasons, _) = frame(&ctx, &mut picker, &d, None, 440.);
    d.catalog = options("2");
    d.catalog_revision += 1;
    let (now, pick) = frame(&ctx, &mut picker, &d, Some(reasons["High"]), 440.);
    assert!(pick.is_none());
    assert!(!now.contains_key("High"));
    assert!(
        now.keys()
            .any(|label| label.contains("account list changed"))
    );
}

#[test]
fn walkthrough_resumes_without_persisting_a_chat_or_mutating_model_preferences() {
    let profile = tempfile::tempdir().unwrap();
    let mut picker = Picker::load(profile.path());
    assert_eq!(picker.walkthrough, Walkthrough::Start);
    for step in [
        Walkthrough::Later,
        Walkthrough::Cloud,
        Walkthrough::Local,
        Walkthrough::Done,
    ] {
        picker.walkthrough.store(profile.path(), step).unwrap();
        picker = Picker::load(profile.path());
        assert_eq!(picker.walkthrough, step);
        assert!(picker.prefs.favorites.is_empty() && picker.prefs.recent.is_empty());
    }
    picker.open_defaults();
    assert!(picker.future);
    picker.open();
    assert!(!picker.future);
}

#[test]
fn refresh_and_pending_changes_keep_the_query_and_distinguish_future_from_current() {
    let mut deck = Deck::default();
    deck.online(1);
    deck.active = "live".into();
    let initial = deck.ingest(json!({"type":"chat:session","session":{"id":"live","messages":[]}}));
    let catalog = |request: &Value, route: Value| {
        json!({
        "type":"model:options","request_id":request["request_id"],"session_id":"live",
        "current":route,"providers":[{"id":"garden","mode":"cloud","configured":true,
        "models":[{"id":"oak"},{"id":"elm"}]}]})
    };
    deck.ingest(catalog(&initial[0], json!({})));
    let mut picker = Picker::default();
    picker.open();
    picker.query = "oak".to_owned();
    let refresh = picker.refresh(&mut deck);
    assert_eq!(refresh["type"], "model:options");
    assert_eq!(picker.query, "oak");
    assert!(deck.models_loading());
    deck.ingest(catalog(&refresh, json!({})));
    let route = json!({"mode":"cloud","provider":"garden","model":"oak"});
    deck.chats.get_mut("live").unwrap().draft = "keep".into();
    let change = deck.select(0, picker.pick()).unwrap();
    assert_eq!(change["scope"], "session");
    assert!(!deck.ready() && deck.submit().is_none() && deck.select(1, Pick::Session).is_none());
    let mut applied = json!({"type":"session:settings:ack","operation":"mode:set","request_id":change["request_id"],
        "status":"applied","session_id":"another","route":route});
    deck.ingest(applied.clone());
    assert!(!deck.ready() && deck.default_model.is_null());
    applied["session_id"] = "live".into();
    let refresh = deck.ingest(applied);
    assert_eq!(deck.current().unwrap().route["model"], "oak");
    assert!(deck.default_model.is_null());
    deck.ingest(catalog(&refresh[0], route));
    picker.open_defaults();
    let future = deck.select(1, picker.pick()).unwrap();
    assert!(!deck.ready());
    deck.ingest(
        json!({"type":"mode:ack","request_id":future["request_id"],"status":"applied",
        "route":{"provider":"garden","mode":"cloud","model":"elm"}}),
    );
    assert_eq!(deck.default_model["model"], "elm");
    assert_eq!(deck.current().unwrap().route["model"], "oak");
    assert_eq!(deck.current().unwrap().draft, "keep");
}
#[test]
fn inspect_and_search_for_a_second_model_never_selects_or_changes_filters() {
    for width in [274., 340., 580.] {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut picker = Picker::default();
        let mut deck = deck();
        picker.query = "Kimi".into();
        let (_, chosen) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(chosen.is_none());
        let hit = Id::unique((
            "model-choice",
            &deck.active,
            &deck.catalog[0].key,
            None::<u64>,
        ))
        .with(("info", deck.catalog_revision));
        let position = ctx
            .read_response(hit)
            .expect("model information")
            .rect
            .center();
        let (_, chosen) = frame(&ctx, &mut picker, &deck, Some(position), width);
        assert!(chosen.is_none() && matches!(picker.page, Page::Inspect(_)));
        let (labels, chosen) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(chosen.is_none() && labels.contains_key("Kimi"));
        let (_, chosen) = frame(
            &ctx,
            &mut picker,
            &deck,
            Some(labels["Compare with…"]),
            width,
        );
        assert!(chosen.is_none());
        let (choices, _) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(!choices.contains_key("Kimi"));
        let (_, chosen) = frame(&ctx, &mut picker, &deck, Some(choices["Switch"]), width);
        assert!(chosen.is_none());
        let (pair, chosen) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(chosen.is_none() && pair.contains_key("Kimi") && pair.contains_key("Switch"));
        assert!(pair["Kimi"].x < pair["Switch"].x);
        assert!(pair.contains_key("Clear"));
        deck.catalog_revision += 1;
        let (stale, chosen) = frame(&ctx, &mut picker, &deck, None, width);
        assert!(chosen.is_none() && !stale.contains_key("Kimi") && !stale.contains_key("Switch"));
        let (_, chosen) = frame(&ctx, &mut picker, &deck, Some(stale["Back"]), width);
        assert!(chosen.is_none() && matches!(picker.page, Page::Models));
        assert_eq!(picker.query, "Kimi");
        assert!(picker.prefs.favorites.is_empty() && picker.prefs.recent.is_empty());
    }
}
