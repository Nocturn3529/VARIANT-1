use super::*;
use eframe::egui::{Event, RawInput, epaint::Shape};
use std::time::Instant;

fn draw(view: &mut Desktop, ctx: &Context, events: Vec<Event>, label: &str) -> Option<Pos2> {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(610., 540.))),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| view.attachment_modal(ui.ctx(), false));
    out.textures_delta.clear();
    out.shapes.into_iter().find_map(|shape| match shape.shape {
        Shape::Text(text) if text.galley.text() == label => {
            Some(text.visual_bounding_rect().center())
        }
        _ => None,
    })
}

#[test]
fn a_detached_chooser_cancels_or_attaches_once_only_to_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    std::fs::write(path.join("sample.txt"), "sample").unwrap();
    let root = path.to_str().unwrap().trim_start_matches(r"\\?\");
    for case in ["Cancel", "Escape", "Attach (1)", "reconnect", "change"] {
        let ctx = Context::default();
        let mut view = Desktop::surface(
            Config::fixture(&path),
            Link::disconnected(),
            logo(&ctx),
            true,
        );
        view.deck = super::tests::attachment_deck();
        view.deck.chats.entry("b".into()).or_default();
        assert!(windows::idle(&view));
        view.attachments.local = Some((
            view.deck.epoch,
            "a".into(),
            Box::new(directory::Browser::one_selected_file(root)),
        ));
        assert!(!windows::idle(&view));
        draw(&mut view, &ctx, vec![], case);
        let center = draw(&mut view, &ctx, vec![], case);
        let events = match case {
            "Escape" => vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            "change" => {
                view.deck.active = "b".into();
                vec![]
            }
            "reconnect" => {
                view.deck.online(2);
                vec![]
            }
            _ => {
                let pos = center.unwrap();
                let click = |pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                vec![Event::PointerMoved(pos), click(true), click(false)]
            }
        };
        draw(&mut view, &ctx, events, case);
        assert!(view.attachments.local.is_none(), "{case}");
        let until = Instant::now() + Duration::from_secs(3);
        while view.attachments.busy() {
            assert!(Instant::now() < until);
            view.attachments.poll(&mut view.deck);
            std::thread::yield_now();
        }
        view.attachments.poll(&mut view.deck);
        assert_eq!(
            view.deck.chats["a"].files.items().len(),
            usize::from(case == "Attach (1)"),
            "{case}"
        );
        assert!(view.deck.chats["b"].files.is_empty());
        if matches!(case, "Cancel" | "Escape" | "Attach (1)") {
            assert!(windows::idle(&view), "{case}");
        }
    }
}
