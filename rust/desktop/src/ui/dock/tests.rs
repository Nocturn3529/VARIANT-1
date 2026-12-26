use super::*;

const TOOLS: [Pane; 4] = [Pane::Files, Pane::Changes, Pane::Browser, Pane::Terminal];

fn check(plan: &Plan, area: Rect, open: &[Pane]) {
    let mut seen = Vec::new();
    let mut total = 0.;
    let top = area.top() + if plan.tabs.is_empty() { 0. } else { HEADER };
    for &(p, r) in &plan.slots {
        assert!(r.is_positive() && area.contains_rect(r));
        assert!(r.top() >= top);
        let minimum = match p {
            Pane::Chat => 330.,
            Pane::Files => 180.,
            Pane::Changes => 220.,
            _ => 270.,
        };
        assert!(r.width() + 0.01 >= minimum);
        assert!(open.contains(&p) && !seen.contains(&p));
        for &(other, b) in &plan.slots {
            assert!(p == other || !r.intersect(b).is_positive());
        }
        seen.push(p);
        total += r.area();
    }
    assert!((total - area.width() * (area.bottom() - top)).abs() < 1.);
    for p in open {
        assert!(seen.contains(p) || plan.tabs.contains(p));
    }
    if area.width() >= 600. {
        assert!(seen.contains(&Pane::Chat));
    }
}

#[test]
fn repeated_open_and_close_never_duplicate_a_pane_or_lose_another() {
    let mut t = Tiles::default();
    let mut focus = Pane::Chat;
    t.sync(
        &[
            Pane::Chat,
            Pane::Files,
            Pane::Browser,
            Pane::Files,
            Pane::Chat,
        ],
        &mut focus,
    );
    let copy = t.clone();
    assert_eq!(
        t.items().collect::<Vec<_>>(),
        vec![Pane::Chat, Pane::Files, Pane::Browser]
    );
    t.sync(&[Pane::Chat, Pane::Browser, Pane::Files], &mut focus);
    assert_eq!(t, copy);
    t.sync(&[Pane::Chat, Pane::Files], &mut focus);
    assert_eq!(focus, Pane::Files);
    assert_eq!(t.items().collect::<Vec<_>>(), vec![Pane::Chat, Pane::Files]);
}

#[test]
fn every_valid_outline_matches_committed_geometry() {
    let mut checked = [0; 5];
    for mask in 0..(1 << TOOLS.len()) {
        let mut active = vec![Pane::Chat];
        for (bit, pane) in TOOLS.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                active.push(*pane);
            }
        }
        let mut t = Tiles::default();
        let mut focus = Pane::Chat;
        t.sync(&active, &mut focus);
        for width in [
            480., 541., 589., 599., 600., 699., 700., 870., 919., 920., 1000., 1250., 1470., 2000.,
            2560.,
        ] {
            for height in [400., 620., 744., 752., 900., 1220.] {
                let area = Rect::from_min_size(pos2(215., 36.), vec2(width, height));
                let plan = t.plan(area, focus, false);
                check(&plan, area, &active);
                for &source in &active {
                    if !plan.tabs.is_empty() {
                        let focused = t.plan(area, source, false);
                        assert!(focused.slots.iter().any(|(pane, _)| *pane == source));
                        assert!(focused.proposal(area, source, area.center()).is_none());
                        continue;
                    }
                    assert!(plan.proposal(area, source, pos2(2., 36.)).is_none());
                    for &(target, r) in &plan.slots {
                        for (index, p) in [
                            r.center(),
                            r.left_center() + vec2(3., 0.),
                            r.right_center() - vec2(3., 0.),
                            r.center_top() + vec2(0., 3.),
                            r.center_bottom() - vec2(0., 3.),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let proposed = plan.proposal(area, source, p);
                            if source == target {
                                assert!(proposed.is_none());
                            }
                            let Some((mut next, hint)) = proposed else {
                                continue;
                            };
                            checked[index] += 1;
                            let mut new_focus = source;
                            next.sync(&active, &mut new_focus);
                            let result = next.plan(area, new_focus, false);
                            check(&result, area, &active);
                            assert!(result.tabs.is_empty());
                            assert!(result.slots.contains(&(source, hint)));
                        }
                    }
                }
            }
        }
    }
    assert!(checked.iter().all(|count| *count > 100));
}

#[test]
fn a_hidden_chat_still_gets_an_owner_prompt_and_wide_layout_is_preserved() {
    let mut t = Tiles::default();
    let mut focus = Pane::Chat;
    t.sync(&[Pane::Chat, Pane::Files, Pane::Browser], &mut focus);
    let area = Rect::from_min_size(pos2(215., 36.), vec2(950., 774.));
    let original = t.plan(area, focus, false);
    let small = Rect::from_min_size(pos2(0., 36.), vec2(490., 400.));
    assert_eq!(t.plan(small, focus, false).slots[0].0, Pane::Browser);
    assert_eq!(t.plan(small, focus, true).slots[0].0, Pane::Chat);
    assert_eq!(t.plan(area, focus, false).slots, original.slots);
}

#[test]
fn no_outline_for_a_no_op_or_an_impossible_split() {
    let mut t = Tiles::default();
    let mut focus = Pane::Chat;
    t.sync(&[Pane::Chat, Pane::Terminal], &mut focus);
    let area = Rect::from_min_size(pos2(215., 36.), vec2(850., 515.));
    let plan = t.plan(area, focus, false);
    let chat = plan.slots[0].1;
    assert!(
        plan.proposal(area, focus, chat.right_center() - vec2(10., 0.))
            .is_none()
    );
    assert!(
        plan.proposal(area, focus, chat.center_top() + vec2(0., 2.))
            .is_none()
    );
    assert!(
        plan.proposal(area, focus, chat.left_center() + vec2(3., 0.))
            .is_some()
    );
}

#[test]
fn release_cannot_move_an_old_owners_pane_after_interruption() {
    let mut tiles = Tiles::default();
    let mut focus = Pane::Chat;
    tiles.sync(&[Pane::Chat, Pane::Browser], &mut focus);
    let area = Rect::from_min_size(pos2(215., 36.), vec2(995., 720.));
    let plan = tiles.plan(area, focus, false);
    let pos = plan.slots[0].1.center();
    let mut deck = Deck::default();
    deck.active = "owner".into();
    deck.epoch = 2;
    for case in [
        "valid",
        "switch",
        "reconnect",
        "resize",
        "modal",
        "blur",
        "leave",
        "outside",
        "closing",
    ] {
        let ctx = Context::default();
        let mut dock = Dock {
            tiles: tiles.clone(),
            drag: Some(Drag {
                pane: Pane::Browser,
                owner: if case == "switch" { "other" } else { "owner" }.into(),
                epoch: if case == "reconnect" { 1 } else { 2 },
                area: if case == "resize" {
                    area.expand(1.)
                } else {
                    area
                },
                start: if case == "closing" {
                    Tiles::default()
                } else {
                    tiles.clone()
                },
            }),
            ..Default::default()
        };
        let p = if case == "outside" {
            area.min - vec2(5., 0.)
        } else {
            pos
        };
        let mut moved = false;
        for pressed in [true, false] {
            let mut events = vec![
                Event::PointerMoved(p),
                Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ];
            if !pressed && case == "leave" {
                events.push(Event::PointerGone);
            }
            let input = RawInput {
                events,
                focused: pressed || case != "blur",
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                moved |= dock.update_drag(ui, &plan, area, &deck, !pressed && case == "modal");
            });
            output.textures_delta.clear();
            if pressed && case == "valid" {
                assert_eq!(
                    dock.preview,
                    Some(plan.proposal(area, Pane::Browser, p).unwrap().1)
                );
            }
        }
        assert_eq!(moved, case == "valid", "{case}");
        assert_eq!(dock.tiles == tiles, case != "valid", "{case}");
        assert!(!dock.dragging() && dock.preview.is_none());
    }
}

#[test]
fn project_tree_stays_a_sidebar_on_either_side_until_explicitly_resized() {
    for width in [831., 1160., 1470. - 237.] {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(width, 768.));
        for (side, expected) in [(Pane::Files, 237.), (Pane::Changes, 360.)] {
            for order in [[Pane::Chat, side], [side, Pane::Chat]] {
                let layout = Tiles(order.iter().map(|&pane| vec![pane]).collect());
                let mut plan = layout.plan(area, Pane::Chat, false);
                let width_of = |plan: &Plan| {
                    plan.slots
                        .iter()
                        .find(|(p, _)| *p == side)
                        .unwrap()
                        .1
                        .width()
                };
                assert_eq!(width_of(&plan), expected);
                let sizes = [((order[0], order[1], true), 0.5)].into_iter().collect();
                plan.dividers(&sizes);
                assert!((width_of(&plan) - width / 2.).abs() <= 0.5);
                check(&plan, area, &order);
            }
        }
    }
}

#[test]
fn narrow_three_tool_layout_and_resized_splits_stay_in_bounds() {
    let mut tiles = Tiles::default();
    let panes = [Pane::Chat, Pane::Files, Pane::Browser, Pane::Changes];
    tiles.sync(&panes, &mut Pane::default());
    let area = Rect::from_min_max(pos2(180., 36.), pos2(1240., 795.));
    let mut plan = tiles.plan(area, Pane::Browser, false);
    assert!(plan.tabs.is_empty());
    let widths: Vec<_> = plan.slots.iter().map(|(_, r)| r.width()).collect();
    assert_eq!(widths, vec![366., 180., 282., 232.]);
    let handles = plan.dividers(&Default::default());
    for pointer in [pos2(0., 0.), pos2(9000., 9000.)] {
        let saved = handles
            .iter()
            .map(|s| (s.pair, s.fraction(pointer)))
            .collect();
        for w in [1000., 1030., 1060., 1870.] {
            let bounds = Rect::from_min_size(area.min, vec2(w, area.height()));
            let mut resized = tiles.plan(bounds, Pane::Browser, false);
            resized.dividers(&saved);
            check(&resized, bounds, &panes);
        }
    }
}

#[test]
fn chosen_tabs_keep_chat_and_the_focused_tool() {
    let panes = [Pane::Chat, Pane::Browser, Pane::Changes, Pane::Files];
    let area = Rect::from_min_size(Pos2::ZERO, vec2(1280., 760.));
    let mut dock = Dock::default();
    let tiles = dock.shown(&panes, false);
    dock.view.tabs = true;
    dock.focus = Pane::Changes;
    let plan = dock.plan(&tiles, area, false);
    assert_eq!(plan.tabs, panes[1..]);
    assert_eq!(
        plan.slots.iter().map(|v| v.0).collect::<Vec<_>>(),
        [Pane::Chat, Pane::Changes]
    );
    check(&plan, area, &panes);
}
