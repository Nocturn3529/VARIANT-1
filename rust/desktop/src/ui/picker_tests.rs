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
        if let Some(event) = picker.show(ui, deck, 410., profile.path()) {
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
fn clicking_reasoning_controls_selects_exactly_the_chosen_model_and_option() {
    for width in [274., 440.] {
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
            "id":"opencode-go-workspace","name":"Workspace","mode":"cloud","configured":true,
            "account_binding":value.repeat(64),
            "models":[{"id":"Kimi","reasoning_efforts":["high","max"],"default_reasoning_effort":"max"}]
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
