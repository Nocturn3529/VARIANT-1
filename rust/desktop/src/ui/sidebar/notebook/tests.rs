use super::*;
use crate::deck::notebook::tests::ready;

fn frame(
    ctx: &Context,
    deck: &mut Deck,
    width: f32,
    click: Option<Pos2>,
) -> (FullOutput, Option<Choice>) {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 1300.))),
        ..Default::default()
    };
    if let Some(pos) = click {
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
    let mut intent = None;
    let active = draft_ready(deck);
    let mut output = ctx.run_ui(input, |ui| {
        ui.spacing_mut().item_spacing = vec2(5., 6.);
        let book = &mut deck.notebook;
        intent = if book.editor.is_some() {
            edit(ui, book, Some("Keep only the first quarter"))
        } else {
            browse(ui, book, "a", active)
        };
        assert!(
            ui.min_rect().right() <= width + 1.,
            "{:?} at {width}",
            ui.min_rect()
        );
    });
    output.textures_delta.clear();
    assert!(output.platform_output.commands.is_empty());
    (output, intent)
}

fn click(ctx: &Context, d: &mut Deck, width: f32, label: &str) -> Option<Choice> {
    let (out, intent) = frame(ctx, d, width, None);
    assert!(intent.is_none());
    let pos = out
        .shapes
        .iter()
        .find_map(|c| match &c.shape {
            Shape::Text(run) if run.galley.text() == label => {
                Some(run.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {label}"));
    frame(ctx, d, width, Some(pos)).1
}

#[test]
fn task_goes_into_a_blank_owned_draft_once_without_sending_or_overwriting() {
    for width in [165., 210., 280., 320.] {
        let ctx = Context::default();
        let mut d = ready();
        assert!(click(&ctx, &mut d, width, "Reconcile refunds").is_none());
        let Some(Choice::Draft(entry)) = click(&ctx, &mut d, width, "Use in draft") else {
            panic!()
        };
        assert!(d.current().unwrap().draft.is_empty());
        assert!(draft(&mut d, &entry));
        assert_eq!(
            d.current().unwrap().draft,
            "Task — Reconcile refunds\nGroup refunds by order.\n\nChecks to review\nMatch line totals."
        );
        assert!(d.current().unwrap().pending.is_none());
        assert!(!d.notebook.waiting());
        assert!(click(&ctx, &mut d, width, "Use in draft").is_none());
        assert!(!draft(&mut d, &entry));
        d.chats.get_mut("a").unwrap().draft.clear();
        d.offline();
        assert!(!draft(&mut d, &entry));
    }
}

#[test]
fn creating_and_reviewing_a_note_produces_only_one_explicit_local_save() {
    for width in [165., 280.] {
        let ctx = Context::default();
        let mut d = ready();
        assert!(click(&ctx, &mut d, width, "Handoff").is_none());
        assert!(click(&ctx, &mut d, width, "Use last request").is_none());
        let editing = d.notebook.editor.as_mut().unwrap();
        assert_eq!(editing.entry.body, "Keep only the first quarter");
        editing.entry.title = "Filter".into();
        assert!(click(&ctx, &mut d, width, "Review").is_none());
        assert!(d.notebook.editor.as_ref().unwrap().confirm);
        assert!(!d.notebook.waiting());
        let Some(Choice::Request(Some(save))) = click(&ctx, &mut d, width, "Save note") else {
            panic!()
        };
        assert_eq!(save["type"], "chat:project:notes");
        assert_eq!(save["operation"]["action"], "save");
        assert!(d.notebook.writing());
        assert!(!d.current().unwrap().has_draft());
        assert!(d.notebook.save().is_none());
    }
}
