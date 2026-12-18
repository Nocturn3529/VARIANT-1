use super::*;
use eframe::egui::Key;

impl Smoke {
    pub(super) fn fixture_root(&self) -> PathBuf {
        let base = self.output.canonicalize().unwrap();
        let temp = env::temp_dir().canonicalize().unwrap();
        let run = base.parent().unwrap().parent().unwrap();
        assert_eq!(run.parent(), Some(temp.as_path()));
        assert!(
            run.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("variant1-e2e-")
        );
        assert_eq!(base, run.join("VariantData/native-smoke"));
        base
    }

    fn review_root(&self) -> PathBuf {
        let root = self.fixture_root().join("Review project");
        assert_eq!(root, root.canonicalize().unwrap());
        root
    }

    pub(super) fn desktop_review(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        assert_eq!(env::var("VARIANT1_CUA_DRIVER").as_deref(), Ok("disabled"));
        let Some(p) = app.computer.pending.as_ref() else {
            if self.step == 25
                && app
                    .deck
                    .current()
                    .is_some_and(|c| c.pending.is_none() && c.lines.len() == 4)
            {
                assert_eq!(
                    self.answer_step, 3,
                    "Expected three declined desktop reviews"
                );
            }
            return false;
        };
        assert!(!app.reviews.waiting());
        let (owner, query) = match (self.step, self.answer_step) {
            (7, 0) => (&self.first, "First"),
            (12, 1) => (&self.second, "Second"),
            (25, 2) => (&self.first, "Return"),
            _ => return true,
        };
        assert_eq!(owner, &app.deck.active);
        assert_eq!(p.preview.label, "List open windows");
        assert_eq!(
            p.preview.rows,
            [("Filter", format!(r#""Fixture 東京 {query}""#))]
        );
        if !p.ready() || ctx.will_discard() {
            return true;
        }
        if self.step == 7 && !self.output.join("desktop-review.png").exists() {
            let ready = self.desktop_review_ready.get_or_insert_with(Instant::now);
            if ready.elapsed().as_secs_f32() < ctx.global_style().animation_time {
                return true;
            }
            if self.target.is_none() {
                self.snapshot(ctx, "desktop-review");
                self.target = Some(Pos2::ZERO);
            }
        } else if self.step == 12 {
            for pressed in [true, false] {
                self.input.push(Event::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            }
            self.answer_step += 1;
        } else if let Some(&center) = app.manager.targets.get("Decline desktop action")
            && self.target.replace(center) == Some(center)
        {
            self.target = None;
            self.click(center);
            self.answer_step += 1;
        }
        true
    }

    pub(super) fn assign_project(&mut self, app: &mut Desktop, root: PathBuf) -> bool {
        if matches!(self.step, 4 | 9) && !app.menu && app.deck.ready() {
            use crate::library::{Action, Edit};
            let Some(item) = app.deck.sessions.iter().find(|s| s.id == app.deck.active) else {
                return true;
            };
            if let Some(edit) = &app.deck.library.edit {
                assert!(
                    edit.error.is_empty(),
                    "Could not select the fixture project"
                );
                return true;
            }
            if root != std::path::Path::new(&item.root) {
                if self.review_project_for != item.id {
                    let mut edit = Edit::new(item);
                    edit.root = root.to_str().unwrap().into();
                    let cmd = edit
                        .submit(Action::Project)
                        .expect("Select fixture project");
                    self.review_project_for.clone_from(&item.id);
                    app.deck.library.edit = Some(edit);
                    app.post(Some(cmd));
                }
                return true;
            }
        }
        false
    }
    pub(super) fn patch_review(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if self.assign_project(app, self.review_root()) {
            return true;
        }
        let Some(p) = app.reviews.pending.as_ref() else {
            if self.step == 25
                && app
                    .deck
                    .current()
                    .is_some_and(|c| c.pending.is_none() && c.lines.len() == 4)
            {
                assert_eq!(
                    self.answer_step, 5,
                    "Expected one approval and two explicit refusals"
                );
            }
            return false;
        };
        let root = self.review_root();
        assert_eq!(root, PathBuf::from(&p.preview.cwd));
        let files = &p.preview.files;
        let label = match (self.step, self.answer_step) {
            (7, 0..=2) => {
                assert_eq!(self.first, app.deck.active);
                assert_eq!(files.len(), 3);
                for (f, (name, action)) in files.iter().zip([
                    ("notes.txt", "replace"),
                    ("東京.txt", "create"),
                    ("empty.txt", "delete"),
                ]) {
                    assert_eq!(PathBuf::from(&f.path), root.join(name));
                    assert_eq!(f.action, action);
                }
                assert!(files[0].diff.contains("-before\r\n+after\r\n"));
                assert!(files[1].diff.ends_with("+Hello from the fixture\n"));
                if p.index != self.answer_step {
                    return true;
                }
                if p.index == 0 && !self.output.join("review.png").exists() {
                    if self.target.is_none() {
                        self.snapshot(ctx, "review");
                        self.target = Some(Pos2::ZERO);
                    }
                    return true;
                }
                if p.index < 2 {
                    assert!(!p.ready());
                    "Next file"
                } else {
                    "Apply once"
                }
            }
            (12, 3) => {
                assert_eq!(app.deck.active, self.second);
                assert_eq!(files.len(), 1);
                assert_eq!(root.join("dismissed.txt"), PathBuf::from(&files[0].path));
                if !p.ready() {
                    return true;
                }
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: Key::Escape,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                }
                self.answer_step += 1;
                return true;
            }
            (25, 4) => {
                assert_eq!(app.deck.active, self.first);
                assert_eq!(files.len(), 1);
                assert_eq!(root.join("declined.txt"), PathBuf::from(&files[0].path));
                "Decline patch"
            }
            _ => return true,
        };
        if let Some(&center) = app.manager.targets.get(label)
            && self.target.replace(center) == Some(center)
        {
            self.target = None;
            self.click(center);
            self.answer_step += 1;
        }
        true
    }
}
