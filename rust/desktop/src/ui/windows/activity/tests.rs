use super::*;
use crate::deck::turns::Action;

fn live(ctx: &Context, path: &std::path::Path) -> Window {
    let mut view = Desktop::surface(Config::fixture(path), Link::disconnected(), logo(ctx), true);
    view.deck.online(5);
    view.deck.bind_origin("window_one");
    view.deck.active = "A".into();
    let chat = view.deck.chats.entry("A".into()).or_default();
    chat.loaded = true;
    chat.controls.synced = true;
    let mut handoff = Transfer::new("A".into(), 5);
    assert!(handoff.bind("window_one".into()));
    handoff.phase = Phase::Live;
    Window {
        previous: None,
        handoff,
        view: Box::new(view),
        draft_moved: true,
        reading: false,
        focus: false,
        dock: false,
        quit: false,
        check: false,
        #[cfg(feature = "smoke")]
        capture: None,
    }
}

fn start(w: &mut Window) {
    let d = &mut w.view.deck;
    d.chats.get_mut("A").unwrap().draft = "Start".into();
    let cmd = d.submit().unwrap();
    assert!(d.permits_window_turn(&cmd));
    d.ingest(
        json!({"type":"start","session_id":"A","ticket_id":cmd["ticket_id"],
        "run_id":"run","admission_id":"credit"}),
    );
}

#[test]
fn window_activity_requires_the_current_lease_socket_owner_and_epoch() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let main = Desktop::surface(
        Config::fixture(tmp.path()),
        Link::disconnected(),
        logo(&ctx),
        false,
    );
    for withhold in 0..7 {
        let mut w = live(&ctx, tmp.path());
        assert!(w.can_show_activity());
        match withhold {
            0 => w.handoff.phase = Phase::Unconfirmed,
            1 => w.view.deck.epoch = 8,
            2 => w.view.deck.bind_origin("window_two"),
            3 => w.view.deck.active = "B".into(),
            4 => w.view.link = None,
            5 => w.draft_moved = false,
            _ => w.view.deck.bind_origin(""),
        }
        assert!(!w.live());
        w.show_activity();
        assert!(!w.focus && w.view.pinned_panel.is_none());
        w.received(
            &main,
            json!({"type":"chat:queue_snapshot","session_id":"A","revision":9,
            "schema":"variant1.input-queue.v1","items":[]}),
        );
        assert!(w.view.deck.chats["A"].controls.queue_revision().is_none());
    }
}

#[test]
fn disconnected_window_returns_one_unconfirmed_instruction_and_never_resends() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = live(&Context::default(), tmp.path());
    start(&mut w);
    let d = &mut w.view.deck;
    d.chats.get_mut("A").unwrap().draft = "Correct the total".into();
    let cmd = d.turn_action(Action::Steer).unwrap();
    assert!(d.permits_window_turn(&cmd));
    d.chats.get_mut("A").unwrap().draft = "Later draft".into();
    let mut main = Deck::default();
    main.online(5);
    main.bind_origin("root");
    main.active = "B".into();
    main.chats.entry("B".into()).or_default().draft = "Other draft".into();
    w.view.link = None;
    w.restore(&mut main);
    w.restore(&mut main);
    assert!(!w.live());
    assert_eq!(main.active, "B");
    assert_eq!(main.chats["B"].draft, "Other draft");
    assert_eq!(main.chats["A"].draft, "Later draft");
    assert!(main.chats["A"].controls.uncertain());
    main.active = "A".into();
    let commands=main.ingest(json!({"type":"chat:session","session":{"id":"A","runtime":{"active_run_id":"run",
        "active_admission_id":"credit"},"messages":[{"role":"user","ticket_id":"first","text":"Start"}]}}));
    assert!(
        commands
            .iter()
            .all(|c| c["type"] != "chat" && c["type"] != "chat:queue:continue")
    );
    let query = commands
        .iter()
        .find(|c| c["type"] == "chat:execution:get")
        .unwrap();
    assert_eq!(query["ticket_id"], cmd["ticket_id"]);
    assert!(main.submit().is_none());
    let mut answer = json!({"type":"chat:execution","session_id":"A","ticket_id":cmd["ticket_id"],
        "request_id":"old","submission":{"ticket_id":cmd["ticket_id"],"status":"absent"},
        "queue":{"session_id":"A","schema":"variant1.input-queue.v1","revision":1,"items":[]}});
    main.ingest(answer.clone());
    assert_eq!(main.chats["A"].draft, "Later draft");
    answer["request_id"] = query["request_id"].clone();
    assert!(main.ingest(answer.clone()).is_empty());
    main.ingest(answer);
    assert_eq!(main.chats["A"].draft, "Correct the total\n\nLater draft");
    assert!(main.chats["A"].controls.ready());
    assert_eq!(main.chats["B"].draft, "Other draft");
}

#[test]
fn activity_navigation_targets_the_exact_window_and_keeps_goals_read_only() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut window = live(&ctx, tmp.path());
    start(&mut window);
    let deck = &mut window.view.deck;
    deck.chats.get_mut("A").unwrap().controls.pause = Pause::Paused;
    deck.ingest(json!({"type":"chat:queue_snapshot","session_id":"A","schema":"variant1.input-queue.v1",
        "revision":4,"items":[{"chat_id":"A","ticket_id":"q","state":"parked","delivery":"follow_up","text":"Private queue"}]}));
    assert_eq!(window.activity_summary(), "Paused · 1 on hold");
    let mut windows = Windows::default();
    windows.entries.insert("A".into(), window);
    let mut render = |hit| {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(244., 140.))),
            ..Default::default()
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
        let mut output = ctx.run_ui(input, |ui| {
            windows.chat_menu_entry(ui, "A", "A title", 5);
        });
        output.textures_delta.clear();
        output
            .shapes
            .into_iter()
            .filter_map(|clip| {
                let Shape::Text(t) = clip.shape else {
                    return None;
                };
                Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                ))
            })
            .collect::<HashMap<_, _>>()
    };
    let labels = render(None);
    assert!(labels.contains_key("Paused · 1 on hold") && !labels.contains_key("Private queue"));
    render(Some(labels["Activity"]));
    let w = windows.entries.get_mut("A").unwrap();
    assert!(w.focus && w.view.pinned_panel == Some(Control::Queue));
    let query = json!({"type":"goal:current:get","session_id":"A","request_id":uuid::Uuid::new_v4().to_string()});
    assert!(allowed("A", &query) && !allowed("B", &query));
    for kind in [
        "goal:submit",
        "goal:control",
        "children:start",
        "peers:send",
        "chat:session:switch",
    ] {
        let mut cmd = query.clone();
        cmd["type"] = kind.into();
        assert!(!allowed("A", &cmd));
    }
}
