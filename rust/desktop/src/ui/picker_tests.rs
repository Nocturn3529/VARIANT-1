use super::*;
use serde_json::json;
use std::collections::HashMap;

fn frame(
    ctx: &Context,
    picker: &mut Picker,
    deck: &Deck,
    hit: Option<Pos2>,
    width: f32,
) -> (HashMap<String, Pos2>, Option<(usize, Pick)>) {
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
