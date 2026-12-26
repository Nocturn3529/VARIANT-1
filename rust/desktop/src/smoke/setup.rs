use super::*;

impl Smoke {
    pub(super) fn setup(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let trial = if cfg!(feature = "bundled") {
            env::args_os()
                .nth(1)
                .is_some_and(|arg| arg == "--trial-profile")
        } else {
            env::var("VARIANT1_RUST_HOST_MODE").as_deref() == Ok("native-trial")
        };
        assert_eq!(app.trial_profile, trial);
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty() && chat.draft.is_empty());
        assert!(app.deck.setting.is_none());
        let ready = |label| app.manager.targets.contains_key(label);
        if trial {
            assert!(app.tasks.error.is_empty(), "{}", app.tasks.error);
            if app.tasks.open && (!app.tasks.loaded || app.tasks.busy()) {
                return;
            }
        }
        let target = match self.step {
            0 | 30 => {
                assert!(!app.settings.open && !app.menu && app.accounts.is_none());
                assert!(ready("Continue setup"));
                if self.step == 30 {
                    assert_eq!(
                        fs::read_to_string(self.output.join("setup-chat")).unwrap(),
                        app.deck.active
                    );
                    "Settings"
                } else {
                    fs::write(self.output.join("setup-chat"), &app.deck.active).unwrap();
                    self.snapshot(ctx, "setup-welcome");
                    ""
                }
            }
            1 if self.output.join("setup-welcome.png").exists() => "Continue setup",
            2 if app.menu && ready("With a cloud provider") => "With a cloud provider",
            40 if app.menu && ready("Open Accounts") => {
                assert!(
                    app.accounts.is_none() && app.settings.local.is_none() && app.server.is_none()
                );
                "Open Accounts"
            }
            3 if ready("Credential access…") => "Get started",
            4 if app.accounts.is_none() && ready("Browse local models") => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "get-started");
                ""
            }
            5 if self.output.join("get-started.png").exists() => "Browse local models",
            6 if app
                .settings
                .local
                .as_ref()
                .is_some_and(|library| !library.busy()) =>
            {
                "Get started"
            }
            7 if app.settings.local.is_none() && app.server.is_none() => "Review existing server",
            8 if app.settings.server
                && app.server.as_ref().is_some_and(|panel| {
                    matches!(panel.stage, crate::local_server::Stage::Unavailable(_))
                }) =>
            {
                "Get started"
            }
            9 if app.server.is_none() && ready("Open model picker") => "Open model picker",
            10 if app.menu && !app.settings.open && ready("Model setup") => "",
            11 if app.menu && ready("Model setup") => {
                self.snapshot(ctx, "empty-picker");
                ""
            }
            12 if self.output.join("empty-picker.png").exists() => "Model setup",
            13 if app.settings.open && !app.menu && ready("Open Accounts") => "Diagnostics",
            14 if ready("Run checks") => {
                assert!(!app.settings.diagnostics_complete());
                "Run checks"
            }
            15 if app.settings.diagnostics_complete() => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "diagnostics");
                ""
            }
            16 if self.output.join("diagnostics.png").exists() => "Close settings",
            31 if app.settings.open => "Get started",
            32 if ready("Open Accounts") && app.accounts.is_none() => "Close settings",
            17 | 33 if trial && !app.menu && !app.settings.open => "Automations",
            18 | 34 if app.tasks.open && app.tasks.loaded && ready("Run history") => {
                assert!(!ready("New automation"));
                "Run history"
            }
            19 | 35 if app.tasks.history && ready("Schedules") => {
                assert!(!ready("New automation"));
                "Schedules"
            }
            20 | 36 if !app.tasks.history && ready("Run history") => {
                assert!(!ready("New automation"));
                "Close automations"
            }
            17 | 33 | 21 | 37
                if !app.menu
                    && !app.settings.open
                    && !app.tasks.open
                    && ready("Continue setup") =>
            {
                fs::write(self.output.join("ready"), b"no provider configured").unwrap();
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
        self.step = match self.step {
            2 => 40,
            40 => 3,
            n => n + 1,
        };
        eprintln!("Native smoke step {}", self.step);
    }
}
