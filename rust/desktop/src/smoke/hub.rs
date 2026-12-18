use super::*;
use crate::local_models::hub::{ORIGIN, Operation, Page, fixture};
use serde_json::{Value, json};

pub(crate) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_HUB").as_deref() == Ok("1")
        && env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
}

impl Smoke {
    pub(crate) fn library_inventory(&self, frame: &mut Value) {
        self.fixture_root();
        assert_eq!(frame["operation"], "get");
        assert_eq!(frame["ok"], true);
        let data = &mut frame["result"];
        assert_eq!(
            data["hub_review"],
            json!({"schema":"variant1.hub.v1","origin":ORIGIN,
            "saved_key_available":false,"credential_revision":""})
        );
        assert_eq!(data["jobs"], json!([]));
        assert_eq!(data["installed"], json!([]));
        data["hub_review"] = fixture::capability();
    }

    pub(crate) fn library_reply(&self, value: &Value) -> Value {
        self.fixture_root();
        assert_eq!(self.step, 0);
        let a = &value["action"];
        let op = a["operation"].as_str().unwrap();
        assert!(matches!(op, "search" | "files" | "download" | "cancel"));
        if op == "cancel" {
            assert_eq!(
                a,
                &json!({"operation":"cancel","job_id":format!("download_{}","7".repeat(32))})
            );
        } else {
            assert_eq!(a["origin"], ORIGIN);
            if op == "search" && self.answer_step <= 8 {
                assert_eq!(a["credential"], "saved");
                assert_eq!(a["credential_revision"], "e".repeat(64));
            } else {
                assert_eq!(a["credential"], "anonymous");
                assert_eq!(a["credential_revision"], "");
            }
        }
        assert!(value.get("key").is_none() && value.get("chat_id").is_none());
        fixture::reply(value)
    }

    pub(super) fn model_library(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty() && chat.draft.is_empty());
        let library = app.settings.local.as_ref();
        let panel = library.and_then(|l| l.hub.as_ref());
        let reviewing = panel.and_then(|p| p.reviewing()).map(|(k, _)| k);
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
                assert!(
                    p.page == Page::Installed
                        && p.query.is_empty()
                        && !p.use_key
                        && p.jobs.is_empty()
                        && p.catalog.is_none()
                        && reviewing.is_none()
                );
                if self.step == 30 {
                    "Close settings"
                } else {
                    "Find models"
                }
            }
            (0, 3) => "Hub query",
            (0, 4) => {
                self.input.push(Event::Text("Granite".into()));
                ""
            }
            (0, 5) if panel.is_some_and(|p| p.query == "Granite") => "Hub key",
            (0, 6) if panel.is_some_and(|p| p.use_key) => "Hub search",
            (0, 7) if reviewing == Some(Operation::Search) => "Hub back",
            (0, 8) if panel.is_some_and(|p| !p.use_key && p.results.is_none()) => "Hub search",
            (0, 9) if reviewing == Some(Operation::Search) => "Hub approve",
            (0, 10) if panel.is_some_and(|p| p.results.is_some()) && self.capture_ready() => {
                self.snapshot(ctx, "hub-search");
                ""
            }
            (0, 11) if root.join("hub-search.png").exists() => "Hub files 0",
            (0, 12) if reviewing == Some(Operation::Files(0)) => "Hub approve",
            (0, 13) => "Hub variant 0",
            (0, 14) => "Hub variant 1",
            (0, 15)
                if panel
                    .and_then(|p| p.catalog.as_ref()?.selected())
                    .is_some_and(|s| s.files.len() == 3)
                    && self.capture_ready() =>
            {
                self.snapshot(ctx, "hub-files");
                ""
            }
            (0, 16) if root.join("hub-files.png").exists() => "Hub download",
            (0, 17) if reviewing == Some(Operation::Download) && self.capture_ready() => {
                self.snapshot(ctx, "hub-review");
                ""
            }
            (0, 18) if root.join("hub-review.png").exists() => "Hub approve",
            (0, 19) if panel.is_some_and(|p| p.jobs.len() == 1 && p.catalog.is_none()) => {
                "Hub cancel 0"
            }
            (0, 20) if reviewing == Some(Operation::Cancel(0)) && self.capture_ready() => {
                self.snapshot(ctx, "hub-cancel");
                ""
            }
            (0, 21) if root.join("hub-cancel.png").exists() => "Hub approve",
            (0, 22)
                if panel.is_some_and(|p| {
                    p.blocked
                        && p.notice
                            .is_some_and(|s| s.starts_with("Cancellation requested"))
                }) =>
            {
                "Refresh downloads"
            }
            (0, 23) if panel.is_some_and(|p| p.page == Page::Downloads && p.jobs.is_empty()) => {
                "Close settings"
            }
            (0, 24) | (30, 3) if !app.settings.open && library.is_none() => {
                fs::write(root.join("ready"), b"library verified").unwrap();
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
        eprintln!("Native smoke step {} hub {}", self.step, self.answer_step);
    }
}
