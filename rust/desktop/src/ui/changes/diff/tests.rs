use super::*;

fn sample(side: Side) -> Patch {
    let mut lines = vec![
        "@@ -1,20 +1,19 @@".into(),
        "-π = old".into(),
        "-left".into(),
        "+π = new".into(),
    ];
    let mut numbers = vec![
        [None, None],
        [Some(1), None],
        [Some(2), None],
        [None, Some(1)],
    ];
    for n in 3..=20 {
        lines.push(format!(" context {n}"));
        numbers.push([Some(n), Some(n - 1)]);
    }
    lines.extend([
        "@@ -81 +80 @@".into(),
        "-left end".into(),
        "+right end".into(),
    ]);
    numbers.extend([[None, None], [Some(81), None], [None, Some(80)]]);
    Patch {
        #[cfg(target_os = "macos")]
        intent: None,
        file: Change {
            path: "sample.rs".into(),
            side,
            status: "Modified",
        },
        lines,
        numbers,
        added: 2,
        removed: 3,
    }
}

#[test]
fn paired_and_inline_rows_keep_exact_indices_even_after_folding() {
    let patch = sample(Side::Working);
    let mut view = View::default();
    let split = view.layout(&patch, true);
    assert_eq!(split.hunks, [(0, 0), (22, 21)]);
    assert_eq!(
        &split.rows[..4],
        &[
            Row::Header(0),
            Row::Split(Some(1), Some(3)),
            Row::Split(Some(2), None),
            Row::Split(Some(4), Some(4)),
        ]
    );
    let inline = view.layout(&patch, false);
    assert_eq!(inline.hunks, [(0, 0), (22, 22)]);
    assert_eq!(
        &inline.rows[1..4],
        &[
            Row::Inline(1, Some(3)),
            Row::Inline(2, None),
            Row::Inline(3, Some(1))
        ]
    );
    view.closed.insert(0);
    let folded = view.layout(&patch, true);
    assert_eq!(
        folded.rows,
        [
            Row::Header(0),
            Row::Header(22),
            Row::Split(Some(23), Some(24))
        ]
    );
    let end = patch.lines.len();
    assert_eq!(&patch.lines[end - 1], "+right end");
}

#[test]
fn highlighting_respects_multibyte_boundaries_and_non_overlapping_affixes() {
    for (line, peer, expected) in [
        ("π = 文字🙂;", "π = 한글🙂;", "文字"),
        ("ABC", "ABBC", ""),
        ("ababa", "aba", "ba"),
        ("unmodified", "unmodified", ""),
        ("", "new", ""),
    ] {
        assert_eq!(&line[cells::edited(line, peer)], expected);
    }
}

fn draw(
    ctx: &Context,
    view: &mut View,
    patch: &Patch,
    width: f32,
    click: Option<Pos2>,
) -> FullOutput {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 230.))),
        ..Default::default()
    };
    if let Some(pos) = click {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut out = ctx.run_ui(input, |ui| {
        view.show(ui, patch);
        assert!(ui.min_rect().right() <= width + 1.);
    });
    out.textures_delta.clear();
    assert!(out.platform_output.commands.is_empty());
    out
}

fn text(out: &FullOutput, caption: &str) -> Option<Rect> {
    out.shapes.iter().find_map(|s| {
        let Shape::Text(t) = &s.shape else {
            return None;
        };
        let r = t.visual_bounding_rect();
        (t.galley.text() == caption && s.clip_rect.contains(r.center())).then_some(r)
    })
}

#[test]
fn only_the_current_working_row_opens_files_in_either_layout() {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let mut view = View::default();
    for width in [160., 320., 740.] {
        for side in [Side::Working, Side::Staged, Side::Committed] {
            let patch = sample(side);
            let frame = draw(&ctx, &mut view, &patch, width, None);
            let old = text(&frame, "π = old").unwrap();
            let new = text(&frame, "π = new").unwrap();
            if width > 540. {
                assert!(old.center().x < width / 2. && new.center().x > width / 2.);
                assert!((old.center().y - new.center().y).abs() < 1.);
            } else {
                assert!(old.center().y < new.center().y);
            }
            draw(&ctx, &mut view, &patch, width, Some(old.center()));
            assert!(view.jump.is_none());
            draw(&ctx, &mut view, &patch, width, Some(new.center()));
            assert_eq!(view.jump, (side == Side::Working).then_some(3));
        }
    }
}

#[test]
fn hunk_stepper_reveals_the_target_and_split_toggle_preserves_navigation() {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let patch = sample(Side::Working);
    let mut view = View::default();
    let frame = draw(&ctx, &mut view, &patch, 680., None);
    let next = text(&frame, "Hunk 1/2").unwrap().right_center() + vec2(14., 0.);
    assert!(text(&frame, "right end").is_none());
    draw(&ctx, &mut view, &patch, 680., Some(next));
    let end = draw(&ctx, &mut view, &patch, 680., None);
    assert_eq!(view.current, 1);
    assert!(text(&end, "right end").is_some());
    let inline = text(&end, "Inline").unwrap().center();
    draw(&ctx, &mut view, &patch, 680., Some(inline));
    assert!(view.inline);
    let end = draw(&ctx, &mut view, &patch, 680., None);
    assert!(text(&end, "right end").is_some());
    let fold = text(&end, "Fold all").unwrap().center();
    draw(&ctx, &mut view, &patch, 680., Some(fold));
    let folded = draw(&ctx, &mut view, &patch, 680., None);
    assert!(text(&folded, "right end").is_none());
    assert_eq!(view.closed.len(), 2);
    let prev = text(&folded, "Hunk 2/2").unwrap().left_center() - vec2(14., 0.);
    draw(&ctx, &mut view, &patch, 680., Some(prev));
    let first = draw(&ctx, &mut view, &patch, 680., None);
    assert!(text(&first, "π = new").is_some());
    assert_eq!(view.closed.len(), 1);
}
