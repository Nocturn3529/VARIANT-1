use super::*;
use crate::local_server::Stage;

impl Smoke {
    pub(super) fn existing_server(&mut self, app: &Desktop, ctx: &Context, port: u16) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        assert_ne!(port, 0);
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty() && chat.draft.is_empty());
        let selected = chat.route["provider"] == "local" && chat.route["model"] == "team/model-id";
        let stage = app.server.as_ref().map(|p| &p.stage);
        if let Some(Stage::Offer { review, .. }) = stage {
            assert_eq!(review.runtime_id, "mlx");
            assert_eq!(review.endpoint, format!("http://127.0.0.1:{port}/v1"));
            assert_eq!(review.model, "team/model-id");
            assert_eq!(review.context_size, 8192);
        }
        if let Some(Stage::Notice(note)) = stage
            && !note.contains("cancelled")
        {
            panic!("Existing server fixture failed. {note}");
        }
        let offer = |on, reviewing| matches!(stage,Some(Stage::Offer{attached,confirming,..}) if *attached==on && *confirming==reviewing);
        let label = match self.step {
            0 | 30 => {
                assert!(!app.settings.open && stage.is_none());
                if self.step == 0 {
                    assert!(!selected);
                    fs::write(root.join("server-owner"), &app.deck.active).unwrap();
                } else {
                    assert_eq!(
                        fs::read_to_string(root.join("server-owner")).unwrap(),
                        app.deck.active
                    );
                    assert!(selected);
                }
                "Settings"
            }
            1 | 31 if app.settings.open => "Existing server",
            2 if offer(false, false) => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "existing-server");
                ""
            }
            3 if root.join("existing-server.png").exists() => "Review connection…",
            4 if offer(false, true) => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "server-connect");
                ""
            }
            5 if root.join("server-connect.png").exists() => "Cancel",
            6 if matches!(stage, Some(Stage::Notice(_))) => "Refresh server settings",
            7 if offer(false, false) => "Review connection…",
            8 if offer(false, true) => "Connect for this chat",
            9 if selected && matches!(stage, Some(Stage::Saved { attached: true })) => {
                "Refresh server settings"
            }
            10 if selected && offer(true, false) => "Review disconnect…",
            11 if offer(true, true) => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "server-disconnect");
                ""
            }
            12 if root.join("server-disconnect.png").exists() => "Disconnect chat",
            13 if selected && matches!(stage, Some(Stage::Saved { attached: false })) => {
                "Refresh server settings"
            }
            14 | 32 if offer(false, false) && selected => "Close settings",
            15 | 33 if !app.settings.open && stage.is_none() && selected => {
                fs::write(root.join("ready"), "server disconnected").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !label.is_empty() {
            let Some(&pos) = app.manager.targets.get(label) else {
                return;
            };
            if self.target.replace(pos) != Some(pos) {
                return;
            }
            self.target = None;
            if self.step == 8 {
                fs::write(root.join("server-consent"), "fixture").unwrap();
            }
            self.click(pos);
        }
        self.step += 1;
        eprintln!("Native smoke step {} existing server", self.step);
    }
}
