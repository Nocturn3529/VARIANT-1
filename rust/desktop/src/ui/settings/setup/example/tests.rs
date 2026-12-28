use super::super::tests::{current, options};
use super::*;
use crate::deck::attachments::File;
use crate::ui::settings::tests::render;

fn route(deck: &mut Deck, provider: &str, mode: &str, scoped: bool) {
    let mut frame = options(deck, true);
    frame["current"]["provider"] = json!(provider);
    frame["current"]["mode"] = json!(mode);
    frame["providers"][0]["id"] = json!(provider);
    frame["providers"][0]["mode"] = json!(mode);
    if scoped {
        frame["providers"][0]["account_binding"] = json!("d".repeat(64));
    }
    deck.ingest(frame);
}

#[test]
fn destination_tracks_the_current_route_and_never_guesses_a_key_plan() {
    let mut deck = current();
    assert!(destination(&deck).contains("Choose a model"));
    for (provider, mode, bound, expected) in [
        ("chatgpt", "cloud", true, "Plan usage or credits"),
        ("chatgpt", "cloud", false, "unavailable"),
        ("openai", "cloud", false, "OpenAI API"),
        ("xai", "cloud", true, "xAI API"),
        ("gemini", "cloud", false, "API charges"),
        ("local", "local", false, "Local route"),
        ("minimax-cn", "cloud", false, "depends on your key"),
        ("opencode-go", "cloud", false, "balance charges"),
        ("custom-fixture", "cloud", false, "Custom endpoint"),
        ("garden", "cloud", false, "Billing unconfirmed"),
    ] {
        route(&mut deck, provider, mode, bound);
        let label = destination(&deck);
        assert!(label.contains(expected), "{provider} · {label}");
        assert!(!label.contains(&"d".repeat(64)));
        deck.refresh_models();
        assert!(destination(&deck).contains("unconfirmed"));
    }
}

#[test]
fn empty_draft_only_and_follow_up_only_after_the_recorded_example() {
    let mut deck = current();
    let first = Example::for_chat(&deck).unwrap();
    assert_eq!(first, Example::First);
    let chat = deck.chats.get_mut("orchard").unwrap();
    chat.draft = " ".into();
    assert!(!first.insert(&mut deck));
    let chat = deck.chats.get_mut("orchard").unwrap();
    assert_eq!(chat.draft, " ");
    chat.draft.clear();
    let csv = File::from_bytes("mine.csv", b"keep,me\n1,2".to_vec()).unwrap();
    chat.files.add(vec![csv]).unwrap();
    assert!(!first.insert(&mut deck));
    assert_eq!(deck.current().unwrap().files.items().len(), 1);
    deck.chats.get_mut("orchard").unwrap().files.remove(0);
    assert!(first.insert(&mut deck));
    assert_eq!(deck.current().unwrap().draft, FIRST);
    assert!(deck.current().unwrap().pending.is_none());
    assert!(FIRST.ends_with("B42,2026-12-02,11"));
    assert_eq!(FIRST.split_once("\n\n").unwrap().1.lines().count(), 6);
    for question in ["A different question", FIRST] {
        deck.chats.get_mut("orchard").unwrap().draft.clear();
        deck.ingest(
            json!({"type":"chat:session","session":{"id":"orchard","messages":[
            {"role":"user","text":question},{"role":"assistant","text":"Two orders."}]}}),
        );
        assert!(!first.insert(&mut deck));
        assert_eq!(Example::FollowUp.insert(&mut deck), question == FIRST);
    }
    assert_eq!(deck.current().unwrap().draft, NEXT);
    assert!(deck.current().unwrap().pending.is_none());
}

#[test]
fn example_click_in_chat_or_setup_only_populates_the_current_composer() {
    for width in [220., 302., 520., 760.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let root = tempfile::tempdir().unwrap();
        let mut app = Desktop::surface(
            Config::fixture(root.path()),
            Link::disconnected(),
            logo(&ctx),
            false,
        );
        app.deck = current();
        route(&mut app.deck, "openai", "cloud", false);
        let draw = |app: &mut Desktop, hit: Option<Pos2>, settings: bool| {
            let mut draft = false;
            let (labels, cmd) = render(&ctx, hit, width, |ui| {
                if settings {
                    app.example_guide(ui);
                } else {
                    let composer = Rect::from_min_size(pos2(0., 400.), vec2(width, 112.));
                    let (top, action) = app.example_strip(ui, composer, 390., 0.);
                    assert!(top <= 390.);
                    draft = action;
                }
                None
            });
            assert!(cmd.is_none());
            if draft {
                app.insert_example(&ctx);
            }
            labels
        };
        for setup in [false, true] {
            app.settings.open = setup;
            app.settings.guide = setup;
            let labels = draw(&mut app, None, setup);
            assert!(app.deck.current().unwrap().draft.is_empty());
            draw(&mut app, Some(labels["Draft CSV example"]), setup);
            let chat = app.deck.current().unwrap();
            assert_eq!(chat.draft, FIRST);
            assert_eq!(chat.route["provider"], "openai");
            assert!(chat.pending.is_none() && chat.lines.is_empty());
            assert!(!app.settings.open && app.deck.setting.is_none());
            let filled = draw(&mut app, None, false);
            assert!(!filled.contains_key("Draft CSV example"));
            assert!(filled.keys().any(|key| key.starts_with("OpenAI API")));
            app.deck.chats.get_mut("orchard").unwrap().draft.clear();
        }
        app.pinned = true;
        assert!(!draw(&mut app, None, false).contains_key("Draft CSV example"));
        app.insert_example(&ctx);
        assert!(app.deck.current().unwrap().draft.is_empty());
    }
}

#[test]
fn first_turn_needs_a_distinct_send_even_after_the_editor_gets_focus() {
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let root = tempfile::tempdir().unwrap();
    let mut app = Desktop::surface(
        Config::fixture(root.path()),
        Link::disconnected(),
        logo(&ctx),
        false,
    );
    app.deck = current();
    route(&mut app.deck, "chatgpt", "cloud", true);
    let draw = |app: &mut Desktop, hit: Option<Pos2>| {
        let (labels, cmd) = render(&ctx, hit, 620., |ui| {
            app.conversation(ui, ui.max_rect(), true);
            None
        });
        assert!(cmd.is_none());
        labels
    };
    let labels = draw(&mut app, None);
    assert!(labels.contains_key("ChatGPT · Plan usage or credits"));
    draw(&mut app, Some(labels["Draft CSV example"]));
    let labels = draw(&mut app, None);
    assert!(labels.contains_key("ChatGPT · Plan usage or credits"));
    let chat = app.deck.current().unwrap();
    assert!(chat.notice.is_empty() && chat.pending.is_none() && app.deck.notice.is_empty());
    assert_eq!(chat.draft, FIRST);
    let send = app.send.center();
    draw(&mut app, Some(send));
    // No transport is connected in this fixture. A submit attempt is
    // therefore observable as a recovered draft and a delivery notice.
    let chat = app.deck.current().unwrap();
    assert_eq!(chat.draft, FIRST);
    assert!(chat.notice.contains("Could not send"), "{}", chat.notice);
}
