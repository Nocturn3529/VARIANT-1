use super::*;
use crate::workbench::Files;
use std::fs;

struct Project {
    temp: tempfile::TempDir,
    owner: Owner,
    files: Files,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::write(root.join("alpha.md"), "# Draft\n\nhello").unwrap();
        fs::write(root.join("beta.rs"), "let β = 2;\nlet 東京 = 3;\n").unwrap();
        fs::write(root.join("delta.bin"), [0, 1, 3]).unwrap();
        let owner = Owner::preview("a", root).unwrap();
        let mut files = Files::default();
        files.workspace(&owner);
        let mut project = Self { temp, owner, files };
        project.wait();
        project
    }

    fn wait(&mut self) {
        let start = Instant::now();
        while self.files.busy() {
            self.files.poll();
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn action(&mut self, action: Action) {
        self.files.start(&self.owner, action);
        self.wait();
    }

    fn entry(&mut self, index: usize) -> Selection {
        self.files
            .workspace(&self.owner)
            .selection(&self.owner, None, index)
            .unwrap()
    }
}

fn context() -> Context {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    ctx
}

fn input(size: Vec2, events: Vec<Event>) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        events,
        ..Default::default()
    }
}

fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
    [true, false]
        .map(|pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            modifiers,
            repeat: false,
        })
        .to_vec()
}

fn click(pos: Pos2) -> Vec<Event> {
    let mut events = vec![Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }));
    events
}

#[test]
fn split_keeps_a_usable_list_and_moves_below_or_takes_the_compact_tile() {
    let ctx = context();
    let mut split = layout::Split::default();
    for (width, height) in [(596., 580.), (216., 712.), (160., 310.), (216., 221.)] {
        let mut drawn = ctx.run_ui(input(vec2(width, height), vec![]), |ui| {
            let (list, page) = split.split(ui, true);
            assert!(ui.max_rect().contains_rect(page));
            if height < 286. {
                assert!(list.is_none());
                return;
            }
            let list = list.unwrap();
            assert!(ui.max_rect().contains_rect(list));
            assert!(!list.intersects(page));
            if width > 460. {
                assert!(list.right() < page.left() && list.width() >= 184. && page.width() >= 184.);
            } else {
                assert!(
                    list.bottom() < page.top() && list.height() >= 116. && page.height() >= 116.
                );
            }
        });
        drawn.textures_delta.clear();
    }
}

#[test]
fn preview_opens_the_same_selection_after_a_sort_but_rejects_replacements() {
    let mut project = Project::new();
    let item = project.entry(1);
    assert!(matches!(read(&item), Ok(Content::Text(_))));
    assert!(read(&project.entry(2)).is_err());
    let source = Source::Saved(item.clone());
    let root = project.temp.path();
    fs::write(root.join("a.txt"), "earlier").unwrap();
    project.action(Action::Refresh);
    assert!(matches!(
        source.edit(project.files.workspace(&project.owner)),
        Some(Action::Tree(None, 2))
    ));
    let path = project.temp.path().join("beta.rs");
    fs::rename(&path, project.temp.path().join("old.rs")).unwrap();
    fs::write(&path, "new").unwrap();
    assert!(item.read_text().is_err());
    project.action(Action::Refresh);
    assert!(
        source
            .edit(project.files.workspace(&project.owner))
            .is_none()
    );
}

#[test]
fn file_navigation_in_read_only_folders_never_dispatches_an_edit() {
    let mut project = Project::new();
    fs::create_dir(project.temp.path().join("sub")).unwrap();
    project.action(Action::Refresh);
    let state = project.files.workspace(&project.owner);
    assert!(tree::navigation(&Action::Tree(None, 0), state));
    assert!(!tree::navigation(&Action::Tree(None, 1), state));
    for action in [
        Action::Open(1),
        Action::Save,
        Action::Select(Some(0)),
        Action::Reload,
        Action::Discard,
    ] {
        assert!(!tree::navigation(&action, state));
    }
}

#[test]
fn preview_tracks_arrow_keys_space_and_enter_without_starting_an_editor() {
    let ctx = context();
    let mut project = Project::new();
    let owner = project.owner.clone();
    let state = project.files.workspace(&owner);
    let mut reader = Reader::default();
    let mut manager = Manager::default();
    let mut render = |events: Vec<Event>, reader: &mut Reader| {
        let mut intent = None;
        let mut out = ctx.run_ui(input(vec2(620., 480.), events), |ui| {
            intent = tree::show(
                ui,
                state,
                project.temp.path(),
                tree::Access::Project {
                    manager: &mut manager,
                    changes: None,
                    attach: true,
                },
                Some(reader),
            );
        });
        out.textures_delta.clear();
        let first = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.text() == "alpha.md" => Some(t.pos + t.galley.size() / 2.),
            _ => None,
        });
        if let Some(Intent::Preview(parent, index)) = &intent {
            reader.select(state.selection(&owner, *parent, *index).unwrap(), state);
        }
        (first, intent)
    };
    let first = render(vec![], &mut reader).0.unwrap();
    assert!(matches!(
        render(click(first), &mut reader).1,
        Some(Intent::Preview(None, 0))
    ));
    render(vec![], &mut reader);
    assert!(matches!(
        render(key(Key::ArrowDown, Modifiers::NONE), &mut reader).1,
        Some(Intent::Preview(None, 1))
    ));
    assert_eq!(reader.selected().unwrap(), Path::new("beta.rs"));
    render(vec![], &mut reader);
    assert!(matches!(
        render(key(Key::Enter, Modifiers::NONE), &mut reader).1,
        Some(Intent::Browse(Action::Tree(None, 1)))
    ));
    assert!(matches!(
        render(key(Key::Space, Modifiers::NONE), &mut reader).1,
        Some(Intent::Toggle)
    ));
    assert!(state.tabs.is_empty());
}

#[test]
fn editor_preview_and_search_do_not_change_unsaved_text() {
    let mut project = Project::new();
    project.action(Action::Open(0));
    let state = project.files.workspace(&project.owner);
    state.tabs[0].draft = "# Draft\n\nunsaved 東京".into();
    let id = state.tabs[0].id;
    let mut reader = Reader::default();
    reader.follow(state, &project.owner);
    assert!(matches!(reader.source,Some(Source::Tab{id:doc, dirty:true,..}) if doc==id));
    let ctx = context();
    let mut manager = Manager::default();
    for frame in 0..5 {
        let events = match frame {
            1 => key(Key::F, Modifiers::COMMAND),
            2 => vec![Event::Text("東京".into())],
            _ => Vec::new(),
        };
        let mut out = ctx.run_ui(input(vec2(216., 520.), events), |ui| {
            if frame == 0 {
                ui.memory_mut(|m| m.request_focus(Id::unique(("file-editor", id))));
            }
            if frame == 4 {
                assert!(reader.show(ui, state, Some(&mut manager)).is_none());
            } else {
                let mut action = None;
                editor(ui, &mut manager, state, 0, &mut action);
                assert!(action.is_none());
            }
            assert!(ui.min_rect().right() <= 217.);
        });
        out.textures_delta.clear();
        assert!(out.platform_output.commands.is_empty());
        if frame == 4 {
            assert!(out.shapes.iter().any(
                |shape| matches!(&shape.shape,Shape::Text(t) if t.galley.text()=="unsaved 東京")
            ));
        }
    }
    assert_eq!(state.tabs[0].find.as_ref().unwrap().query, "東京");
    assert_eq!(state.tabs[0].draft, "# Draft\n\nunsaved 東京");
    assert_eq!(
        fs::read_to_string(project.temp.path().join("alpha.md")).unwrap(),
        "# Draft\n\nhello"
    );
}

#[test]
fn keyboard_navigation_keeps_focus_after_scrolling_past_unrendered_rows() {
    let ctx = context();
    let mut project = Project::new();
    for i in 0..80 {
        fs::write(project.temp.path().join(format!("item{i:02}.rs")), "").unwrap();
    }
    project.action(Action::Refresh);
    let state = project.files.workspace(&project.owner);
    let mut manager = Manager::default();
    let mut run = |events: Vec<Event>| {
        let mut out = ctx.run_ui(input(vec2(224., 360.), events), |ui| {
            tree::show(
                ui,
                state,
                project.temp.path(),
                tree::Access::Project {
                    manager: &mut manager,
                    changes: None,
                    attach: true,
                },
                None,
            );
        });
        out.textures_delta.clear();
        let first = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.text() == "alpha.md" => Some(t.pos + t.galley.size() / 2.),
            _ => None,
        });
        (first, state.selected.clone())
    };
    let first = run(vec![]).0.unwrap();
    run(click(first));
    run(vec![]);
    assert_eq!(
        run(key(Key::End, Modifiers::NONE)).1.unwrap(),
        Path::new("item79.rs")
    );
    for _ in 0..20 {
        run(vec![]);
    }
    assert_eq!(
        run(key(Key::ArrowUp, Modifiers::NONE)).1.unwrap(),
        Path::new("item78.rs")
    );
}

#[test]
fn scrolling_one_preview_does_not_move_the_next_file() {
    let ctx = context();
    let state = Workspace::default();
    let page = |name: &str| Reader {
        source: Some(Source::Tab {
            path: name.into(),
            id: uuid::Uuid::new_v4(),
            dirty: false,
        }),
        page: Page::Ready(Ok(Content::Text(text_view::Text::new(
            Path::new(name),
            format!("first line\n{}", "more lines\n".repeat(300)),
        )))),
        ..Default::default()
    };
    let mut first = page("one.rs");
    let mut next = page("two.rs");
    let at_top = |reader: &mut Reader, events| {
        let mut out = ctx.run_ui(input(vec2(296., 420.), events), |ui| {
            assert!(reader.show(ui, &state, None).is_none());
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .any(|shape| matches!(&shape.shape,Shape::Text(t) if t.galley.text()=="first line"))
    };
    assert!(at_top(&mut first, vec![]));
    for _ in 0..6 {
        at_top(
            &mut first,
            vec![
                Event::PointerMoved(pos2(140., 220.)),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Wheel,
                    delta: vec2(0., -125.),
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
    assert!(!at_top(&mut first, vec![Event::PointerGone]));
    assert!(at_top(&mut next, vec![]));
    assert!(!at_top(&mut first, vec![]));
}

#[test]
fn source_preview_only_lays_out_visible_rows_and_has_no_link_actions() {
    let mut project = Project::new();
    let item = project.entry(1);
    let mut reader = Reader {
        source: Some(Source::Saved(item)),
        page: Page::Ready(Ok(Content::Text(text_view::Text::new(
            Path::new("beta.rs"),
            "// https://example.invalid\nlet β = 42;\n".repeat(3000),
        )))),
        ..Default::default()
    };
    let ctx = context();
    for width in [160., 236., 620.] {
        let mut out = ctx.run_ui(input(vec2(width, 400.), vec![]), |ui| {
            assert!(
                reader
                    .show(ui, project.files.workspace(&project.owner), None)
                    .is_none()
            );
            assert!(ui.min_rect().right() <= width + 1.);
        });
        out.textures_delta.clear();
        let lines = out
            .shapes
            .iter()
            .filter(|shape| matches!(&shape.shape,Shape::Text(t) if t.galley.text()=="let β = 42;"))
            .count();
        assert!((1..=16).contains(&lines));
        assert!(out.platform_output.commands.is_empty());
    }
}
