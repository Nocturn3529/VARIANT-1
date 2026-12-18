use super::*;

impl Smoke {
    pub(super) fn mcp_grant(&mut self, app: &Desktop, ctx: &Context, port: u16) -> bool {
        let status = app.settings.mcp_progress();
        if status == Some("pending") {
            return true;
        }
        let mut typed = None;
        let hit = match (self.step, self.answer_step) {
            (1, 0) if self.output.join("welcome.png").is_file() => {
                self.fixture_root();
                "Settings"
            }
            (1, 1) if app.settings.open => "MCP settings",
            (1, 2) if status.is_some() => "Server ID",
            (1, 3) => {
                typed = Some("loopback-test".into());
                ""
            }
            (1, 4) => "HTTP",
            (1, 5) => "HTTPS endpoint",
            (1, 6) => {
                typed = Some(format!("http://127.0.0.1:{port}/mcp"));
                ""
            }
            (1, 7) => "Add credential",
            (1, 8) => "MCP credential name",
            (1, 9) => {
                typed = Some("X-Test".into());
                ""
            }
            (1, 10 | 14) => "Review connection",
            (1, 11 | 15) if status == Some("empty") => "MCP credential",
            (1, 12) => {
                typed = Some("discard-me".into());
                ""
            }
            (1, 13) if status == Some("filled") => "Cancel",
            (1, 16) => {
                typed = Some(uuid::Uuid::new_v4().simple().to_string());
                ""
            }
            (1, 17) if status == Some("filled") => {
                self.snapshot(ctx, "mcp-review");
                self.answer_step += 1;
                return true;
            }
            (1, 18) if self.output.join("mcp-review.png").is_file() => "Connect",
            (1, 19) if status == Some("Connected for this chat.") => "Disconnect…",
            (1, 20) if status == Some("disconnect") => "Disconnect server",
            (1, 21) if status == Some("Disconnected.") => "Remove…",
            (1, 22) if status == Some("remove") => "Remove from profile",
            (1, 23) if status == Some("Removed from this profile.") => "Close settings",
            (1, 24) if !app.settings.open => {
                assert!(app.deck.current().unwrap().draft.is_empty());
                if self.target.replace(app.model.center()) == Some(app.model.center()) {
                    self.target = None;
                    return false;
                }
                return true;
            }
            (32, 0) if app.deck.ready() && app.deck.active == self.first => "Settings",
            (32, 1) if app.settings.open => "MCP settings",
            (32, 2) if status.is_some() => "Refresh servers",
            (32, 3) if status == Some("no servers") => "Close settings",
            (32, 4) if !app.settings.open => return false,
            (1 | 32, _) => return true,
            _ => return false,
        };
        if let Some(text) = typed {
            self.input.push(Event::Text(text));
        } else {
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
        eprintln!("Native smoke step {} MCP {}", self.step, self.answer_step);
        true
    }
}
