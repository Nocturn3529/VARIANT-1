use super::*;

impl Smoke {
    pub(super) fn external_context(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.draft.is_empty());
        assert_eq!(chat.lines.len(), 2);
        assert_eq!(chat.lines[0].text, "Cobalt entry Δ — local note");
        assert_eq!(chat.lines[1].text, "Saved fixture response");
        let (phase, id) = app.settings.context_step().unwrap_or_default();
        let target = match (self.step, self.answer_step, phase) {
            (_, 0, "") => {
                assert_eq!(
                    fs::read_to_string(root.join("setup-chat")).unwrap(),
                    app.deck.active
                );
                "Settings"
            }
            (_, 1, "") => "External context",
            (0, 2 | 5, "empty") => "Capture view…",
            (0, 3, "review") if self.capture_ready() => {
                self.snapshot(ctx, "context-capture");
                ""
            }
            (0, 4, "review") if root.join("context-capture.png").exists() => "Back",
            (0, 6, "review") => "Save view",
            (0, 7, "status") => {
                fs::write(root.join("saved-view"), id).unwrap();
                "Read entries"
            }
            (0, 8, "read") if self.capture_ready() => {
                self.snapshot(ctx, "context-read");
                ""
            }
            (0, 9, "read") if root.join("context-read.png").exists() => "External context query",
            (0, 10, "read") => {
                self.input.push(Event::Text("Cobalt".into()));
                ""
            }
            (0, 11, "query") => "Search view",
            (0, 12, "search") if self.capture_ready() => {
                self.snapshot(ctx, "context-search");
                ""
            }
            (0, 13, "search") if root.join("context-search.png").exists() => "Expand entry",
            (0, 14, "detail") if self.capture_ready() => {
                self.snapshot(ctx, "context-entry");
                ""
            }
            (0, 15, "detail") if root.join("context-entry.png").exists() => "Close settings",
            (30, 2, "listed") => {
                assert_eq!(fs::read_to_string(root.join("saved-view")).unwrap(), id);
                "Open saved view"
            }
            (30, 3, "status") => {
                assert_eq!(fs::read_to_string(root.join("saved-view")).unwrap(), id);
                "Read entries"
            }
            (30, 4, "read") => "Close settings",
            (0, 16, "") | (30, 5, "") if !app.settings.open => {
                let status = if self.step == 30 {
                    "view reopened"
                } else {
                    "view inspected"
                };
                fs::write(root.join("ready"), status).unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !target.is_empty() {
            let Some(&pos) = app.manager.targets.get(target) else {
                return;
            };
            if self.target.replace(pos) != Some(pos) {
                return;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} context {}",
            self.step, self.answer_step
        );
    }
}
