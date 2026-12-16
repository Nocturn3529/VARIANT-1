use super::*;
use crate::tool_catalog::Change;

impl Smoke {
    pub(super) fn tool_catalog(&mut self, app: &Desktop, ctx: &Context) {
        assert_eq!(self.first, app.deck.active);
        let tools = &app.tools;
        let snapshot = tools.snapshot.as_ref();
        if !tools.waiting() && !tools.note.is_empty() && snapshot.is_none() {
            panic!(
                "Synthetic test catalog read at step {} failed. {}",
                self.step, tools.note
            );
        }

        let label = match self.step {
            200 => {
                self.fixture_root();
                "Context"
            }
            201 => "Context tools",
            220 => "Chats and windows",
            221 => "Tool catalog",
            202 | 204 if !tools.confirming() && !tools.waiting() && snapshot.is_some() => {
                let s = snapshot.unwrap();
                assert_eq!(s.catalog.category.as_deref(), Some("build"));
                assert!(!s.catalog.rebase);
                assert_eq!(s.kernel_label(), "Python is running");
                if self.step == 202 {
                    self.catalog_revision = s.catalog.revision;
                    fs::write(
                        self.output.join("live-reset.json"),
                        serde_json::to_vec(&s.live_reset()).unwrap(),
                    )
                    .unwrap();
                } else {
                    assert_eq!(s.catalog.revision, self.catalog_revision);
                    if !s.live_reset() {
                        self.step = 207;
                        return;
                    }
                }
                if s.live_reset() {
                    "Reset tools…"
                } else {
                    "Close Python…"
                }
            }
            203 if tools.confirming() => "Cancel tool change",
            205 if tools.confirming() => "Reset tools",
            206 if !tools.waiting() && snapshot.is_some() && !tools.confirming() => {
                let s = snapshot.unwrap();
                assert!(
                    s.live_reset()
                        && s.catalog.revision > self.catalog_revision
                        && s.catalog.category.is_none()
                );
                assert!(tools.note.contains("reset"));
                self.step = 207;
                return;
            }
            207 => "Close Tool catalog",
            208 if !tools.active(&app.deck) && app.manager.targets.contains_key("Chat draft") => {
                self.click(app.manager.targets["Chat draft"]);
                self.step = 23;
                return;
            }
            222 if !tools.waiting() && snapshot.is_some() => {
                let s = snapshot.unwrap();
                assert_eq!(s.action(), Some(Change::Rebase));
                assert_eq!(s.catalog.enabled, 0);
                self.catalog_revision = s.catalog.revision;
                "Update catalog…"
            }
            223 if tools.confirming() => {
                self.snapshot(ctx, "tool-catalog");
                self.step += 1;
                return;
            }
            224 if tools.confirming() && self.output.join("tool-catalog.png").exists() => {
                "Update catalog"
            }
            225 if !tools.waiting() && !tools.confirming() && snapshot.is_some() => {
                let s = snapshot.unwrap();
                assert_eq!(s.action(), Some(Change::Reset));
                assert!(s.catalog.enabled > 0 && s.catalog.category.is_none());
                assert_eq!(s.catalog.revision, self.catalog_revision + 1);
                assert!(tools.note.contains("current tool catalog"));
                "Reset tools…"
            }
            226 if tools.confirming() => "Reset tools",
            227 if !tools.waiting() && !tools.confirming() && snapshot.is_some() => {
                let s = snapshot.unwrap();
                assert_eq!(s.action(), Some(Change::Reset));
                assert_eq!(s.catalog.revision, self.catalog_revision + 2);
                assert!(tools.note.contains("reset"));
                self.step = 33;
                return;
            }
            _ => return,
        };
        let Some(&center) = app.manager.targets.get(label) else {
            return;
        };
        if self.target.replace(center) != Some(center) {
            return;
        }
        self.target = None;
        self.click(center);
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
}
