use super::*;

fn file(path: &str, side: Side) -> Change {
    Change {
        path: path.to_owned(),
        side,
        status: "Modified",
    }
}

#[test]
fn evidence_filter_is_literal_and_leaves_selection_to_review() {
    let rows = [
        file("src/X.csv.bak", Side::Working),
        file("src/X.csv", Side::Staged),
        file("other/src/X.csv", Side::Working),
        file("src/x.csv", Side::Working),
        file("src/X.csv", Side::Working),
    ];
    let lifetime = std::sync::Arc::new(());
    let mut review = Review {
        exact: Some(ReviewTarget {
            path: "src/X.csv".into(),
            lifetime: std::sync::Arc::downgrade(&lifetime),
        }),
        ..Default::default()
    };
    review.expire_target();
    assert_eq!(review.sequence(&rows, None), [4, 1]);
    assert!(review.paths(&rows[..4], Side::Working).is_empty());
    drop(lifetime);
    review.expire_target();
    assert!(review.exact.is_none());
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
fn file_navigation_respects_filters_collapsed_folders_and_both_sides_of_a_path() {
    let rows = [
        file("src/first.txt", Side::Working),
        file("docs/b.txt", Side::Working),
        file("docs/a.txt", Side::Working),
        file("docs/b.txt", Side::Staged),
        file("readme.md", Side::Working),
    ];
    let mut state = Review {
        order: navigation::Order::Name,
        search: Some("TXT".into()),
        ..Default::default()
    };
    assert_eq!(state.sequence(&rows, None), [2, 1, 0, 3]);
    assert_eq!(state.sequence(&rows, Some(&rows[1])), [2, 0, 3]);
    state.order = navigation::Order::Folder;
    state.folders.insert(Id::unique((Side::Working, "docs")));
    assert_eq!(state.sequence(&rows, None), [0, 3]);
    state.search = None;
    state.collapsed[1] = true;
    assert_eq!(state.sequence(&rows, None), [4, 0]);
    state.scope = Some(Side::Staged);
    assert!(state.sequence(&rows, None).is_empty());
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
        #[cfg(target_os = "macos")]
        intent: None,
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

#[test]
fn historical_commit_headings_survive_folding_the_previous_hunk() {
    let lines = [
        "Commit abc",
        "@@ -1 +1 @@",
        "-a",
        "+b",
        "Commit def",
        "@@ -1 +1 @@",
        "-b",
        "+c",
    ]
    .map(str::to_owned);
    let mut view = diff::View::default();
    view.closed.insert(1);
    assert_eq!(view.rows(&lines), [0, 1, 4, 5, 6, 7]);
}

#[test]
fn branch_and_commit_controls_fit_small_and_large_panes_without_issuing_requests() {
    use crate::workbench::changes::history::{Branch, Commit, History, Range, Totals};
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let mut state = History::default();
    state.catalog.branches.push(Branch {
        name: "very-long-branch".repeat(30),
        oid: "a".repeat(40),
        current: true,
        remote: false,
    });
    state.catalog.branches.push(Branch {
        name: "remote/main".into(),
        oid: "b".repeat(40),
        current: false,
        remote: true,
    });
    state.scope.base = Some(1);
    state.scope.range = Range::Unique;
    state.common = Some("c".repeat(40));
    state.count = Some(80);
    for i in 0..50 {
        state.commits.push(Commit {
            oid: format!("{:040x}", i + 1),
            parent: None,
            merge: i == 0,
            author: "Test User".into(),
            date: "2027-01-01 UTC".into(),
            subject: "a b c d ".repeat(50),
            totals: Some(Totals {
                files: 2,
                added: 24,
                removed: 12,
                binary: 0,
            }),
        });
    }
    state.more = true;
    state.toggle(1, false);
    for width in [180., 224., 420., 640.] {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 430.))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let mut view = diff::View::default();
            assert!(history::show(ui, &mut state, &mut view).is_none());
            assert!(
                ui.min_rect().right() <= width + 1.,
                "{width} {:?}",
                ui.min_rect()
            );
        });
        out.textures_delta.clear();
        assert_eq!(state.selected, [1]);
        assert!(out.platform_output.commands.is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn hunk_button_reviews_only_that_section_and_cannot_write_without_confirmation() {
    use crate::workbench::changes::actions::Operation;
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/draft\n").unwrap();
    let initial = (0..60).map(|i| format!("line {i}\n")).collect::<String>();
    fs::write(root.join("notes.txt"), &initial).unwrap();
    let owner = Owner::preview("review", root.clone()).unwrap();
    let mut changes = Changes::default();
    changes.open = true;
    let wait = |state: &mut Changes| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while state.busy() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(3));
            state.poll(Some(&owner), 9);
        }
        assert_eq!(state.error, None);
    };
    changes.request(&owner, 9, None);
    wait(&mut changes);
    changes.request(&owner, 9, Some(0));
    wait(&mut changes);
    changes.review_change(Some(Operation::Stage));
    changes.confirm_change(&owner, 9);
    wait(&mut changes);
    let index = fs::read(root.join(".git/index")).unwrap();
    let saved = initial
        .replace("line 2\n", "first change\n")
        .replace("line 51\n", "second change\n");
    fs::write(root.join("notes.txt"), &saved).unwrap();
    changes.refresh(&owner, 9, 3);
    wait(&mut changes);
    changes.request(&owner, 9, Some(0));
    wait(&mut changes);

    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let mut manager = Manager::default();
    let mut draw = |state: &mut Changes, locked, click: Option<Pos2>| {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(620., 540.))),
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
        let mut frame = ctx.run_ui(input, |ui| show(ui, &mut manager, state, &owner, 9, locked));
        frame.textures_delta.clear();
        assert!(frame.platform_output.commands.is_empty());
        frame
    };
    let find = |frame: &FullOutput, label: &str| {
        frame.shapes.iter().find_map(|s| {
            let Shape::Text(t) = &s.shape else {
                return None;
            };
            let center = t.visual_bounding_rect().center();
            (t.galley.text() == label && s.clip_rect.contains(center)).then_some(center)
        })
    };
    let offer = "Stage hunk…";
    assert!(find(&draw(&mut changes, true, None), offer).is_none());
    let first = draw(&mut changes, false, None);
    draw(&mut changes, false, Some(find(&first, offer).unwrap()));
    assert!(changes.reviewing_change() && !changes.busy());
    let review = draw(&mut changes, false, None);
    assert!(find(&review, "+first change").is_some());
    assert!(find(&review, "+second change").is_none());
    assert!(find(&review, "Stage hunk").is_some());
    draw(&mut changes, false, Some(find(&review, "Cancel").unwrap()));
    assert!(!changes.reviewing_change() && !changes.busy());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    let again = draw(&mut changes, false, None);
    draw(&mut changes, false, Some(find(&again, offer).unwrap()));
    draw(&mut changes, true, None);
    assert!(!changes.reviewing_change() && !changes.busy());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), saved);
}
