use super::*;
use crate::workbench::{Owner, changes::Side};

impl Smoke {
    pub(super) fn changes(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let root = self.fixture_root().join("Review 東京");
        assert_eq!(root.canonicalize().unwrap(), root);
        #[cfg(windows)]
        let root = super::files_windows::local_project(root);
        if self.assign_project(app, root.clone()) {
            return true;
        }
        let view = &app.files.changes;
        if !matches!(self.step, 13 | 32) {
            assert!(!view.open && !view.busy());
            return false;
        }
        if !app.deck.ready() || view.busy() {
            return true;
        }
        let Some(item) = app.deck.sessions.iter().find(|s| s.id == app.deck.active) else {
            return true;
        };
        assert_eq!(PathBuf::from(&item.root), root);
        let Some(owner) = Owner::from_chat(item) else {
            return true;
        };
        let active = view.active(&owner, app.deck.epoch);
        let first = app.deck.active == self.first;
        assert!(
            view.error.is_none(),
            "Changes view failed. {:?}",
            view.error
        );
        let patch = view.patch.as_ref();
        let hit = match (self.step, self.answer_step) {
            (_, 0) if first => {
                assert!(!view.open && !view.busy() && view.list.is_none());
                "Review changes"
            }
            (13, 1) | (32, 1) if active && view.list.is_some() => {
                let list = view.list.as_ref().unwrap();
                assert_eq!(list.branch(), "field-notes");
                assert_eq!(list.rows.len(), 3);
                assert_eq!(list.rows[0].path, "Guide 東京.md");
                let untracked = if cfg!(windows) { "new.txt" } else { ":new.txt" };
                assert_eq!(list.rows[1].path, untracked);
                assert_eq!(list.rows[1].status, "New");
                assert_eq!(list.rows[2].path, "Guide 東京.md");
                assert_eq!(list.rows[2].side, Side::Staged);
                if self.step == 32 {
                    "Hide changes"
                } else {
                    self.snapshot(ctx, "changes");
                    ""
                }
            }
            (13, 2) if self.output.join("changes.png").exists() => "Changed path 0",
            (13, 3) if patch.is_some() => {
                let p = patch.unwrap();
                assert_eq!(p.file.side, Side::Working);
                assert_eq!((p.added, p.removed), (1, 1));
                assert!(p.lines.contains(&"-Ready for review.".into()));
                assert!(p.lines.contains(&"+Updated with an example.".into()));
                self.snapshot(ctx, "diff");
                ""
            }
            (13, 4) if self.output.join("diff.png").exists() => "All changes",
            (13, 5) if patch.is_none() => "Changed path 2",
            (13, 6) if patch.is_some() => {
                let p = patch.unwrap();
                assert_eq!(p.file.side, Side::Staged);
                assert!(p.lines.contains(&"-Original note.".into()));
                assert!(p.lines.contains(&"+Ready for review.".into()));
                if cfg!(windows) {
                    self.snapshot(ctx, "staged");
                }
                ""
            }
            (13, 7) if !cfg!(windows) || self.output.join("staged.png").exists() => "Pin diff",
            (13, 8) if patch.is_none() && view.live.held.is_some() => "Changed path 0",
            (13, 9 | 10) if patch.is_some() && view.live.held.is_some() => {
                let held = view.live.held.as_ref().unwrap();
                let current = patch.unwrap();
                assert_eq!(held.file.side, Side::Staged);
                assert_eq!(current.file.side, Side::Working);
                assert_eq!(held.file.path, current.file.path);
                assert!(held.lines.contains(&"+Ready for review.".into()));
                assert!(current.lines.contains(&"-Ready for review.".into()));
                if self.answer_step == 9 {
                    "Refresh changes"
                } else {
                    "Unpin diff"
                }
            }
            (13, 11) if view.live.held.is_none() && patch.is_some() => {
                app.change(Some(&self.second));
                ""
            }
            (13, 12) if app.deck.active == self.second && !active => {
                assert!(!view.open && view.list.is_none() && patch.is_none());
                "Review changes"
            }
            (13, 13) if active && app.deck.active == self.second && view.list.is_some() => {
                "Refresh changes"
            }
            (13, 14) if active && app.deck.active == self.second && view.list.is_some() => {
                "Changed path 1"
            }
            (13, 15) if patch.is_some() => {
                let p = patch.unwrap();
                assert_eq!(p.lines, ["+Notebook • Δelta"]);
                app.change(Some(&self.first));
                ""
            }
            (13, 16) if first && !active && patch.is_none() => "Hide changes",
            (13, 17) | (32, 2) if !view.open => return false,
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} changes {}",
            self.step, self.answer_step
        );
        true
    }
}
