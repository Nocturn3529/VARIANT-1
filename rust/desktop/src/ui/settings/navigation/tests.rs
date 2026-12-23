use super::*;
use std::collections::HashMap;

fn deck(plugins: bool) -> Deck {
    let mut deck = Deck::default();
    deck.online(1);
    deck.active = "example".into();
    deck.chats.entry(deck.active.clone()).or_default().loaded = true;
    deck.plugin_review = plugins;
    deck.service_key_review = true;
    deck.web_search_choices = true;
    deck.usage_summary = true;
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    crate::managed_browser::tests::register(&mut deck);
    deck
}

fn frame(
    ctx: &Context,
    deck: &Deck,
    size: Vec2,
    scale: f32,
    events: Vec<Event>,
) -> (HashMap<String, Pos2>, CursorIcon, Option<Page>) {
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    let mut input = RawInput {
        screen_rect: Some(screen),
        events,
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    let mut selected = None;
    let mut output = ctx.run_ui(input, |ui| {
        let (_, next) = sections(
            ui,
            Page::General,
            true,
            true,
            deck,
            &mut sidebar::Manager::default(),
        );
        if let Some(page) = next {
            assert!(selected.replace(page).is_none());
        }
    });
    output.textures_delta.clear();
    let mut visible = HashMap::new();
    for shape in output.shapes {
        if let Shape::Text(text) = shape.shape {
            let rect = text.visual_bounding_rect();
            if screen.contains_rect(rect) && shape.clip_rect.contains_rect(rect) {
                visible.insert(text.galley.text().to_owned(), rect.center());
            }
        }
    }
    (visible, output.platform_output.cursor_icon, selected)
}

fn click(pos: Pos2) -> Vec<Event> {
    let mut events = vec![Event::PointerMoved(pos)];
    for pressed in [true, false] {
        events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    events
}

#[test]
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn browser_requires_registration_and_opens_only_for_a_readable_chat() {
    let size = vec2(650., 480.);
    let ctx = Context::default();
    desktop_style(&ctx);
    let mut d = deck(true);
    frame(&ctx, &d, size, 1., vec![]);
    let (visible, _, _) = frame(&ctx, &d, size, 1., vec![]);
    let pos = visible["Browser"];
    assert_eq!(frame(&ctx, &d, size, 1., click(pos)).2, Some(Page::Browser));
    d.chats.get_mut("example").unwrap().history_unavailable = true;
    assert!(!Page::Browser.enabled(&d));
    d.managed_browser.reset();
    let (visible, _, _) = frame(&ctx, &d, size, 1., vec![]);
    assert!(!visible.contains_key("Browser"));
}

#[test]
fn desktop_control_is_visible_and_clickable_with_the_desktop_style() {
    for (size, scale) in [
        (vec2(780., 484.), 2.),
        (vec2(650., 480.), 1.),
        (vec2(734., 480.), 1.25),
    ] {
        for plugins in [true, false] {
            let ctx = Context::default();
            desktop_style(&ctx);
            let d = deck(plugins);
            let paint = |events| frame(&ctx, &d, size, scale, events);
            paint(vec![]);
            let (visible, _, page) = paint(vec![]);
            assert!(page.is_none());
            for &(_, pages) in GROUPS {
                for &entry in pages {
                    assert_eq!(
                        visible.contains_key(entry.name()),
                        plugins || entry != Page::Plugins,
                        "{entry:?} at {size:?}, scale {scale}, plugins {plugins}"
                    );
                }
            }
            let pos = visible["Desktop control"];
            let (hovered, cursor, page) = paint(vec![Event::PointerMoved(pos)]);
            assert_eq!(cursor, CursorIcon::PointingHand);
            assert!(page.is_none());
            assert_eq!(hovered["Desktop control"], pos);
            assert_eq!(paint(click(pos)).2, Some(Page::Control));
        }
    }
}
