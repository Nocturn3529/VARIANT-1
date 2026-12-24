use super::*;

fn click(x: f32, y: f32, button: PointerButton) -> Vec<Event> {
    let pos = pos2(x, y);
    let mut events = vec![Event::PointerMoved(pos)];
    for pressed in [true, false] {
        events.push(Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    events
}

fn key(key: Key) -> Vec<Event> {
    vec![Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]
}

fn frame(
    ctx: &Context,
    width: f32,
    events: Vec<Event>,
    mut render: impl FnMut(&mut Ui),
) -> FullOutput {
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 255.))),
        events,
        ..Default::default()
    };
    raw.viewports
        .get_mut(&ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(2.);
    let mut out = ctx.run_ui(raw, |ui| render(ui));
    out.textures_delta.clear();
    out
}

fn strip(ctx: &Context, group: &mut Group, events: Vec<Event>) {
    frame(ctx, 270., events, |ui| {
        group.strip(
            ui,
            Rect::from_min_size(Pos2::ZERO, vec2(270., chrome::TABS)),
            "owner",
        );
    });
}

#[test]
fn close_background_keeps_active_identity_and_releases_only_its_own_binding() {
    let profile = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut group = Group::new(profile.path(), "owner");
    group.add();
    group.add();
    group.bound = group.tabs[0].meta.id.clone();
    let current = group.tabs[1].meta.id.clone();
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, click(31., 15., PointerButton::Middle));
    assert_eq!(group.tabs.len(), 1);
    assert_eq!(group.tabs[group.current].meta.id, current);
    assert!(group.bound.is_empty());
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, click(256., 15., PointerButton::Primary));
    assert_eq!(group.tabs.len(), 2);
    group.bound = current.clone();
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, click(136., 15., PointerButton::Middle));
    assert_eq!(group.tabs.len(), 1);
    assert_eq!(group.bound, current);
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, click(31., 15., PointerButton::Middle));
    assert_eq!(group.tabs.len(), 1);
    assert_eq!(group.current, 0);
    assert_ne!(group.tabs[0].meta.id, current);
    assert!(group.tabs[0].address.is_empty() && group.bound.is_empty() && group.focus);
}

#[test]
fn tab_arrows_wrap_without_rebinding_the_agent() {
    let profile = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut group = Group::new(profile.path(), "owner");
    group.add();
    group.add();
    group.bound = group.tabs[1].meta.id.clone();
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, click(32., 15., PointerButton::Primary));
    assert_eq!(group.current, 0);
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, key(Key::ArrowLeft));
    assert_eq!(group.current, 1);
    strip(&ctx, &mut group, vec![]);
    strip(&ctx, &mut group, key(Key::ArrowRight));
    assert_eq!(group.current, 0);
    assert_eq!(group.bound, group.tabs[1].meta.id);
}

#[test]
fn focused_address_saves_the_committed_page_without_replacing_or_restoring_a_draft() {
    let profile = tempfile::tempdir().unwrap();
    let mut group = Group::new(profile.path(), "second");
    group.add();
    let tab = &mut group.tabs[0];
    let committed = "http://127.0.0.1:12345/other";
    let draft = "https://example.invalid/unsubmitted";
    tab.address = draft.into();
    assert!(tab.record_commit(committed.into(), true));
    assert_eq!(tab.address, draft);
    assert_eq!(tab.loaded, committed);
    assert!(!tab.record_commit(committed.into(), false));
    assert!(!tab.record_commit("file:///unavailable".into(), true));
    assert_eq!(tab.address, draft);
    Saved::write(profile.path(), "second", group.current, &group.tabs).unwrap();
    let restored = Group::new(profile.path(), "second");
    assert_eq!(restored.tabs.len(), 1);
    assert_eq!(restored.current, 0);
    let tab = &restored.tabs[0];
    assert_eq!(tab.address, committed);
    assert_eq!(tab.loaded, committed);
    assert!(tab.view.is_none());
}

#[test]
fn restored_address_requires_go_and_never_copies_or_captures_an_unopened_page() {
    for width in [270., 349., 350., 720.] {
        let ctx = Context::default();
        let mut tab = Tab {
            address: "https://example.invalid/path".into(),
            loaded: "https://example.invalid/path".into(),
            ..Default::default()
        };
        let mut draw = |events| {
            let mut request = chrome::Request::default();
            let out = frame(&ctx, width, events, |ui| {
                request = tab.bar(
                    ui,
                    Rect::from_min_size(Pos2::ZERO, vec2(width, chrome::NAV)),
                    &mut false,
                    true,
                    false,
                );
            });
            assert!(out.platform_output.commands.is_empty());
            assert!(!request.capture);
            request.navigate
        };
        assert!(!draw(vec![]));
        let (pad, step) = if width < 350. { (18., 26.) } else { (20., 31.) };
        for button in 0..3 {
            assert!(!draw(click(
                width - pad - button as f32 * step,
                19.,
                PointerButton::Primary
            )));
        }
        assert!(draw(click(
            width - pad - 3. * step,
            19.,
            PointerButton::Primary
        )));
    }
}

#[test]
fn hidden_pane_drops_pending_capture_and_find_state() {
    let folder = tempfile::tempdir().unwrap();
    let mut browser = Browser::new(folder.path());
    let ctx = Context::default();
    let mut group = Group::new(folder.path(), "owner");
    group.add();
    let tab = &mut group.tabs[0];
    tab.meta.presented = true;
    tab.visible = true;
    tab.toggle_find(&ctx);
    assert!(tab.find.is_some());
    browser.groups.insert("owner".into(), group);
    browser.capture_available = true;
    browser.hide();
    let tab = &browser.groups["owner"].tabs[0];
    assert!(tab.find.is_none() && !tab.meta.presented);
    assert!(!browser.capture_available && !browser.take_capture_request());
}

#[test]
fn wry_without_the_optional_popup_delegate_also_denies_media() {
    for kind in [wry::PermissionKind::Camera, wry::PermissionKind::Microphone] {
        assert!(matches!(permission(kind), wry::PermissionResponse::Deny));
    }
}
