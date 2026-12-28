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

fn draw_panel(
    ctx: &Context,
    browser: &mut Browser,
    width: f32,
    events: Vec<Event>,
    covered: bool,
) -> FullOutput {
    frame(ctx, width, events, |ui| {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(width, 255.));
        browser.panel(ui, &eframe::Frame::_new_kittest(), area, "owner", covered);
    })
}

fn press(ctx: &Context, browser: &mut Browser, width: f32, pos: Pos2) -> FullOutput {
    draw_panel(ctx, browser, width, vec![], false);
    draw_panel(
        ctx,
        browser,
        width,
        click(pos.x, pos.y, PointerButton::Primary),
        false,
    )
}

fn blank(profile: &Path) -> Browser {
    let mut browser = Browser::new(profile);
    browser.open = true;
    browser.local_owner = Some(("owner".into(), 1));
    browser
}

#[test]
fn navigation_field_and_all_tools_fit_at_each_layout_breakpoint() {
    for width in [260., 270., 316., 349., 350., 495., 496., 832.] {
        let rect = Rect::from_min_size(pos2(133.5, 47.), vec2(width, chrome::height(width)));
        let layout = chrome::Layout::new(rect);
        assert!(layout.field.width() >= 128.);
        let mut slots = vec![layout.field, layout.go];
        slots.extend(layout.nav);
        slots.extend(layout.tools);
        for (index, slot) in slots.iter().enumerate() {
            assert!(rect.contains_rect(*slot));
            assert!(slot.width() >= 24. && slot.height() >= 24.);
            assert!(slots[..index].iter().all(|other| !slot.intersects(*other)));
        }
    }
}

#[test]
fn narrow_and_wide_blank_tabs_accept_toolbar_clicks_without_opening_a_page() {
    for width in [260., 316., 460., 832.] {
        let profile = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut browser = blank(profile.path());
        let layout = chrome::Layout::new(Rect::from_min_size(
            pos2(0., chrome::TABS),
            vec2(width, chrome::height(width)),
        ));
        let [copy, image, find, outline, add, console, inspect] = layout.tools;
        press(&ctx, &mut browser, width, outline.center());
        assert!(browser.groups["owner"].tabs[0].outline.is_none());
        let output = press(&ctx, &mut browser, width, copy.center());
        assert!(
            matches!(output.platform_output.commands.as_slice(), [OutputCommand::CopyText(url)] if url == "about:blank")
        );
        press(&ctx, &mut browser, width, find.center());
        assert!(browser.groups["owner"].tabs[0].find.is_some());
        press(&ctx, &mut browser, width, console.center());
        let tab = &browser.groups["owner"].tabs[0];
        assert!(tab.find.is_none() && tab.diagnostics.open);
        press(&ctx, &mut browser, width, console.center());
        assert!(!browser.groups["owner"].tabs[0].diagnostics.open);
        press(&ctx, &mut browser, width, inspect.center());
        let tab = &browser.groups["owner"].tabs[0];
        assert!(tab.diagnostics.open && !tab.diagnostics.inspecting());
        press(&ctx, &mut browser, width, console.center());
        press(&ctx, &mut browser, width, image.center());
        assert!(!browser.take_capture_request());
        assert_eq!(
            browser.groups["owner"].tabs[0]
                .failure
                .as_ref()
                .unwrap()
                .message,
            "Open a page to capture it."
        );
        press(&ctx, &mut browser, width, add.center());
        let group = &browser.groups["owner"];
        assert_eq!((group.tabs.len(), group.current), (2, 1));
        assert!(
            group
                .tabs
                .iter()
                .all(|tab| tab.view.is_none() && tab.loaded.is_empty())
        );
    }
}

#[test]
fn detach_minimize_and_expand_are_independent_and_expire_on_cover() {
    for width in [260., 316., 832.] {
        let profile = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut browser = blank(profile.path());
        let detach = pos2(width - 42., chrome::TABS / 2.);
        let collapse = pos2(width - 14., chrome::TABS / 2.);
        let row = chrome::TABS + chrome::height(width) + chrome::OPTIONS / 2.;
        press(&ctx, &mut browser, width, detach);
        #[cfg(feature = "smoke")]
        assert_eq!(browser.detach_target, Some(detach));
        assert!(browser.take_detach_request() && !browser.take_detach_request());
        assert!(!browser.take_minimize_request());
        press(&ctx, &mut browser, width, collapse);
        assert!(browser.take_minimize_request() && !browser.take_minimize_request());
        for expanded in [false, true] {
            browser.set_expanded(expanded);
            press(&ctx, &mut browser, width, pos2(width - 23., row));
            assert!(browser.take_expand_request() && !browser.take_expand_request());
        }
        for (x, label) in [(0.27, "Compact"), (0.875, "Mobile"), (0.08, "Automatic")] {
            press(&ctx, &mut browser, width, pos2(44., row));
            press(&ctx, &mut browser, width, pos2(width * x, row));
            let out = draw_panel(&ctx, &mut browser, width, vec![], false);
            assert!(
                out.shapes
                    .iter()
                    .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text()==label))
            );
        }
        press(&ctx, &mut browser, width, detach);
        draw_panel(&ctx, &mut browser, width, vec![], true);
        assert!(!browser.take_detach_request());
        #[cfg(feature = "smoke")]
        assert!(browser.detach_target.is_none());
        browser.local_owner = Some(("other".into(), 2));
        press(&ctx, &mut browser, width, detach);
        assert!(!browser.take_detach_request());
    }
}

#[test]
fn viewport_edits_swap_dimensions_without_opening_a_page_and_cancel_on_cover() {
    for width in [260., 316., 832.] {
        let profile = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut browser = blank(profile.path());
        let row = chrome::TABS + chrome::height(width) + chrome::OPTIONS / 2.;
        let click_at = |browser: &mut Browser, x: f32| {
            press(&ctx, browser, width, pos2(x, row));
        };
        click_at(&mut browser, 44.);
        click_at(&mut browser, width * 0.875);
        click_at(&mut browser, 151.);
        click_at(&mut browser, width * 0.5 + 27.);
        click_at(&mut browser, width * 0.5 + 76.);
        let labels = |browser: &mut Browser| {
            draw_panel(&ctx, browser, width, vec![], false)
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let shown = labels(&mut browser);
        assert!(
            shown.iter().any(|l| l == "Custom") && shown.iter().any(|l| l.starts_with("844 × 390")),
            "{shown:?}"
        );
        click_at(&mut browser, 151.);
        click_at(&mut browser, width * 0.5 + 27.);
        draw_panel(&ctx, &mut browser, width, vec![], true);
        assert!(
            labels(&mut browser)
                .iter()
                .any(|l| l.starts_with("844 × 390"))
        );
        assert!(browser.groups["owner"].tabs[0].view.is_none());
    }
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
                    Rect::from_min_size(Pos2::ZERO, vec2(width, chrome::height(width))),
                    &mut false,
                    chrome::Controls {
                        capture: true,
                        idle: true,
                        ..Default::default()
                    },
                );
            });
            assert!(out.platform_output.commands.is_empty());
            assert!(!request.capture);
            request.navigate
        };
        assert!(!draw(vec![]));
        let layout = chrome::Layout::new(Rect::from_min_size(
            Pos2::ZERO,
            vec2(width, chrome::height(width)),
        ));
        for button in &layout.tools[..3] {
            assert!(!draw(click(
                button.center().x,
                button.center().y,
                PointerButton::Primary
            )));
        }
        assert!(draw(click(
            layout.go.center().x,
            layout.go.center().y,
            PointerButton::Primary
        )));
    }
}

#[test]
fn web_search_and_retry_require_a_fresh_click_in_the_enabled_tab() {
    for width in [270., 716.] {
        let ctx = Context::default();
        let mut tab = Tab {
            address: "cats & dogs".into(),
            ..Default::default()
        };
        let draw = |tab: &mut Tab, events, idle, caption: &str| {
            let mut result = None;
            let out = frame(&ctx, width, events, |ui| {
                let mut guest = Rect::from_min_size(Pos2::ZERO, vec2(width, 177.));
                result = tab.address_notice(ui, &mut guest, idle);
                assert_eq!(guest.top(), 30.);
            });
            let center = out
                .shapes
                .iter()
                .find_map(|shape| {
                    let Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    (text.galley.text() == caption).then(|| text.visual_bounding_rect().center())
                })
                .unwrap();
            (result, click(center.x, center.y, PointerButton::Primary))
        };
        let label = "Search the web";
        let (result, events) = draw(&mut tab, vec![], true, label);
        assert!(result.is_none());
        assert!(draw(&mut tab, key(Key::Enter), true, label).0.is_none());
        assert!(draw(&mut tab, events.clone(), false, label).0.is_none());
        draw(&mut tab, vec![], true, label);
        assert_eq!(
            draw(&mut tab, events, true, label).0.as_deref(),
            Some("https://www.google.com/search?q=cats+%26+dogs")
        );
        tab.record_commit("https://good.invalid/".into(), false);
        tab.address_failure("Offline", Some("http://localhost:5173/p".into()));
        let (result, events) = draw(&mut tab, vec![], true, "Retry");
        assert!(result.is_none());
        tab.address = "https://draft.invalid/".into();
        assert!(draw(&mut tab, events.clone(), true, "Retry").0.is_none());
        assert_eq!(tab.address, "https://draft.invalid/");
        tab.address.clone_from(&tab.loaded);
        draw(&mut tab, vec![], true, "Retry");
        assert_eq!(
            draw(&mut tab, events, true, "Retry").0.as_deref(),
            Some("http://localhost:5173/p")
        );
        assert_eq!(tab.loaded, "https://good.invalid/");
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
