use super::*;
use crate::local_models::hub::Operation;
use serde_json::Value;

impl Smoke {
    pub(crate) fn guard_removal(&self, value: &Value) {
        self.fixture_root();
        if value["type"] == "local-models:get" {
            return;
        }
        assert_eq!(value["action"]["operation"], "delete");
        assert_eq!(value["action"]["source"]["repo"], "fixture/owned");
        assert!(
            value["type"] == "local-models:review"
                || value["type"] == "local-models:confirm" && value["approved"] == false
        );
    }

    pub(super) fn removal(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty() && chat.draft.is_empty());
        let library = app.settings.local.as_ref();
        let panel = library.and_then(|l| l.hub.as_ref());
        let reviewed = panel.and_then(|p| p.reviewing()).map(|(kind, _)| kind);
        let hit = match (self.step, self.answer_step) {
            (_, 0) => {
                if self.step == 30 {
                    assert_eq!(
                        fs::read_to_string(root.join("setup-chat")).unwrap(),
                        app.deck.active
                    );
                } else {
                    fs::write(root.join("setup-chat"), &app.deck.active).unwrap();
                }
                "Settings"
            }
            (_, 1) => "Local models",
            (_, 2) if let Some(p) = panel => {
                assert!(reviewed.is_none() && !p.busy());
                let models = &library.unwrap().data.as_ref().unwrap().models;
                assert_eq!(models.len(), 1);
                assert_eq!(p.removable(&models[0]), Some(0));
                if self.step == 30 {
                    "Close settings"
                } else if self.capture_ready() {
                    self.snapshot(ctx, "managed-model");
                    ""
                } else {
                    return;
                }
            }
            (0, 3) if root.join("managed-model.png").exists() => "Remove model 0",
            (0, 4) if reviewed == Some(Operation::Remove(0)) && self.capture_ready() => {
                let (_, manifest) = panel.unwrap().removal(0).unwrap();
                assert_eq!(manifest.total_bytes, 24);
                assert_eq!(manifest.files.len(), 3);
                assert_eq!(manifest.metadata_file, "variant1-download.json");
                self.snapshot(ctx, "removal-review");
                ""
            }
            (0, 5) if root.join("removal-review.png").exists() => "Hub back",
            (0, 6) if panel.is_some_and(|p| !p.busy() && !p.blocked) && reviewed.is_none() => {
                "Close settings"
            }
            (0, 7) | (30, 3) if !app.settings.open && library.is_none() => {
                fs::write(root.join("ready"), b"removal declined").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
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
            "Native smoke step {} removal {}",
            self.step, self.answer_step
        );
    }
}
