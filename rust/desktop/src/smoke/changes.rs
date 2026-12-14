use super::*;
use crate::workbench::{Owner, changes::Side};

impl Smoke {
    pub(super) fn changes(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let root = self.fixture_root().join("Review 東京");
        assert_eq!(root.canonicalize().unwrap(), root);
        if self.assign_project(app, root.clone()) {
            return true;
        }
        let view = &app.files.changes;
        if !matches!(self.step, 13 | 32) {
            assert!(!app.files.open && !view.busy());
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
                assert_eq!(list.rows[1].path, ":new.txt");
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
                app.change(Some(&self.second));
                ""
            }
            (13, 7) if app.deck.active == self.second && !active => {
                assert!(view.list.is_none() && patch.is_none());
                "Refresh changes"
            }
            (13, 8) if active && app.deck.active == self.second && view.list.is_some() => {
                "Changed path 1"
            }
            (13, 9) if patch.is_some() => {
                let p = patch.unwrap();
                assert_eq!(p.lines, ["+Notebook • Δelta"]);
                app.change(Some(&self.first));
                ""
            }
            (13, 10) if first && !active && patch.is_none() => "Hide changes",
            (13, 11) | (32, 2) if !app.files.open => return false,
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
