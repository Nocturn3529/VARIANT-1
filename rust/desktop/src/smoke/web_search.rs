use super::*;
use serde_json::{Value, json};

impl Smoke {
    pub(crate) fn search_receipt(&self, request: &Value) -> Value {
        self.fixture_root();
        assert_eq!(
            env::var("VARIANT1_NATIVE_SEARCH_CHOICES").as_deref(),
            Ok("1")
        );
        assert_eq!(self.step, 0);
        assert_eq!(self.answer_step, 9);
        assert_eq!(request["provider"], "disabled");
        assert_eq!(request["confirmed"], true);
        assert_eq!(request.as_object().unwrap().len(), 5);
        json!({"type":"web_search:choices","operation":"select","request_id":request["request_id"],
            "ok":true,"schema":"variant1.search-choices.v1","provider":request["provider"],"review_id":request["review_id"]})
    }

    pub(super) fn search_settings(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.lines.is_empty() && chat.pending.is_none() && chat.draft.is_empty());
        assert!(app.deck.web_search_choices);
        let current = app.settings.search_selection();
        let hit = match (self.step, self.answer_step) {
            (_, 0) => {
                assert!(current.is_none());
                if self.step == 30 {
                    assert_eq!(
                        fs::read_to_string(root.join("setup-chat")).unwrap(),
                        app.deck.active
                    );
                } else {
                    fs::write(root.join("setup-chat"), &app.deck.active).unwrap()
                }
                "Settings"
            }
            (_, 1) if current.is_none() => "Web search",
            (0, 2) if current == Some(("variant1", true)) && self.capture_ready() => {
                self.snapshot(ctx, "search-choices");
                ""
            }
            (0, 3) if root.join("search-choices.png").exists() => "Search provider searxng",
            (0, 4) if self.capture_ready() => {
                self.snapshot(ctx, "search-provider");
                ""
            }
            (0, 5) if root.join("search-provider.png").exists() => "Cancel search choice",
            (0, 6) if current == Some(("variant1", true)) => "Search provider disabled",
            (0, 7) if self.capture_ready() => {
                self.snapshot(ctx, "search-disable");
                ""
            }
            (0, 8) if root.join("search-disable.png").exists() => "Apply search choice",
            (0, 9) if current == Some(("disabled", false)) && self.capture_ready() => {
                assert!(!app.manager.targets.contains_key("Apply search choice"));
                self.snapshot(ctx, "search-saved");
                ""
            }
            (0, 10) if root.join("search-saved.png").exists() => "Refresh search choices",
            (0, 11) | (30, 2) if current == Some(("variant1", true)) => "Close settings",
            (0, 12) | (30, 3) if !app.settings.open && current.is_none() => {
                fs::write(root.join("ready"), b"search choices verified").unwrap();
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
            "Native smoke step {} search {}",
            self.step, self.answer_step
        );
    }
}
