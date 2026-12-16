use super::*;

fn file(path: &str, side: Side) -> Change {
    Change {
        path: path.to_owned(),
        side,
        status: "Modified",
    }
}

#[test]
fn scopes_and_search_keep_the_original_index_for_each_side() {
    let rows = [
        file("src/東京.rs", Side::Working),
        file("src/Readme.txt", Side::Working),
        file("src/東京.rs", Side::Staged),
    ];
    let mut filter = Review::default();
    assert_eq!(filter.paths(&rows, Side::Working), [0, 1]);
    assert_eq!(filter.paths(&rows, Side::Staged), [2]);
    filter.search = Some("  readME ".into());
    assert_eq!(filter.paths(&rows, Side::Working), [1]);
    assert!(filter.paths(&rows, Side::Staged).is_empty());
    filter.scope = Some(Side::Staged);
    filter.search = Some("東京".into());
    assert_eq!(filter.paths(&rows, Side::Staged), [2]);
    assert!(filter.paths(&rows, Side::Working).is_empty());
}

#[test]
fn folding_hunks_keeps_metadata_and_does_not_treat_added_text_as_a_header() {
    let lines = [
        "old mode 100644",
        "@@ -1 +1 @@",
        "-old",
        "+@@ inline",
        " context",
        "@@ -9 +9 @@",
        "-x",
        "+y",
        "\\ No newline at end of file",
    ]
    .map(str::to_owned);
    let mut view = diff::View::default();
    view.closed.insert(1);
    assert_eq!(view.rows(&lines), [0, 1, 5, 6, 7, 8]);
    view.closed.insert(5);
    assert_eq!(view.rows(&lines), [0, 1, 5]);
    view.closed.remove(&1);
    assert_eq!(view.rows(&lines), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn patch_cards_fit_a_narrow_and_a_wide_pane_without_triggering_actions() {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let patch = Patch {
        file: file(
            "example/subdirectory/very-long-path/東京/main.rs",
            Side::Working,
        ),
        lines: vec![
            "@@ -2,2 +2,2 @@".into(),
            " context".into(),
            "-\told".into(),
            format!("+\tlet x = {};", "word".repeat(80)),
        ],
        numbers: vec![
            [None, None],
            [Some(2), Some(2)],
            [Some(3), None],
            [None, Some(3)],
        ],
        added: 1,
        removed: 1,
    };
    for width in [224., 420., 640.] {
        let mut view = diff::View::default();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 320.))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            let header = file_header(ui, &patch.file, Some(&patch));
            assert!(!header.clicked());
            view.show(ui, &patch);
            assert!(ui.min_rect().right() <= width + 1.);
        });
        out.textures_delta.clear();
        assert!(view.closed.is_empty());
        assert!(
            !out.platform_output
                .commands
                .iter()
                .any(|c| matches!(c, OutputCommand::CopyText(_)))
        );
    }
}
