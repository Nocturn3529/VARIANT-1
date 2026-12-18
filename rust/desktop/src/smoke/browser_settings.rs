use super::*;
use crate::browser::preferences::Action;

impl Smoke {
    pub(super) fn browser_settings(
        &mut self,
        app: &mut Desktop,
        ctx: &Context,
        managed: bool,
    ) -> bool {
        let trace = managed && env::var_os("VARIANT1_NATIVE_MANAGED_TRACE").is_some();
        if trace && matches!(self.step, 9 | 12) {
            return self.managed_trace(app, ctx);
        }
        let managed_image = managed && env::var_os("VARIANT1_NATIVE_MANAGED_IMAGE").is_some();
        if managed_image && self.step == 12 && self.answer_step >= 14 {
            return self.managed_image(app, ctx);
        }
        let prefs = &app.browser.preferences;
        assert!(
            prefs.error.is_empty()
                && (app.deck.notice.is_empty()
                    || (trace
                        && app.deck.notice
                            == "Trace permission and any private recording discarded.")),
            "Browser choice failed at {}",
            self.answer_step
        );
        if prefs.busy() {
            return true;
        }
        let hit = match (self.step, self.answer_step) {
            (1, 0) if self.output.join("welcome.png").is_file() => {
                self.fixture_root();
                "Settings"
            }
            (1, 1) if app.settings.open => "Browser settings",
            (1, 2) if prefs.current.is_some() => {
                let status = prefs.current.as_ref().unwrap();
                assert!(status.inherited && !status.selection.embedded);
                assert_eq!(prefs.default.unwrap().label, "Managed browser");
                "List saved recordings"
            }
            (1, 3) if prefs.recordings.is_some() => {
                assert!(prefs.recordings.as_ref().unwrap().is_empty());
                assert!(!app.browser.open);
                let ready = self.browser_settings_ready.get_or_insert_with(Instant::now);
                if ready.elapsed().as_secs_f32() < ctx.global_style().animation_time {
                    return true;
                }
                self.snapshot(ctx, "browser-settings");
                self.answer_step += 1;
                return true;
            }
            (1, 4) if self.output.join("browser-settings.png").is_file() => {
                "Set built-in as default"
            }
            (1, 5) if prefs.confirm_default => "Cancel",
            (1, 6) if !prefs.confirm_default => "Close settings",
            (1, 7) if !app.settings.open => {
                if self.target.replace(app.model.center()) == Some(app.model.center()) {
                    self.target = None;
                    return false;
                }
                return true;
            }
            (1, _) => return true,
            (7, 7) if prefs.prompt() == Some(Action::Choose) => {
                assert_eq!(app.deck.active, self.first);
                self.snapshot(ctx, "browser-choice");
                self.answer_step += 1;
                return true;
            }
            (7, 8) if self.output.join("browser-choice.png").is_file() => "Use built-in",
            (7, 9) if prefs.prompt() == Some(Action::Retry) => {
                let status = prefs.current.as_ref().unwrap();
                assert!(!status.inherited && status.selection.embedded);
                assert!(!app.browser.has_group(&self.first));
                "Retry"
            }
            (7, 7..=9) => return true,
            (12, 10) if prefs.prompt() == Some(Action::Choose) => {
                assert_eq!(app.deck.active, self.second);
                assert!(prefs.current.as_ref().unwrap().inherited);
                if managed {
                    assert!(prefs.can_manage(&app.deck), "Managed browser unavailable");
                    self.browser_settings_ready = None;
                    "Managed…"
                } else {
                    "Cancel"
                }
            }
            (12, 11) if managed && app.settings.open && prefs.confirm_managed => {
                let ready = self.browser_settings_ready.get_or_insert_with(Instant::now);
                if ready.elapsed().as_secs_f32() < ctx.global_style().animation_time {
                    return true;
                }
                self.snapshot(ctx, "managed-review");
                self.answer_step += 1;
                return true;
            }
            (12, 12) if managed && self.output.join("managed-review.png").is_file() => {
                "Allow for this chat"
            }
            (12, 13) if managed && prefs.prompt() == Some(Action::Retry) => {
                let status = prefs.current.as_ref().unwrap();
                assert!(!status.inherited && status.selection.managed && !app.settings.open);
                assert!(!app.browser.has_group(&self.second));
                if managed_image { "Retry" } else { "Cancel" }
            }
            (12, 10) => return true,
            (12, 11..=13) if managed => return true,
            (13, _) if app.deck.ready() && app.deck.active == self.first => {
                assert_eq!(
                    self.answer_step,
                    if managed_image {
                        25
                    } else if managed {
                        14
                    } else {
                        11
                    }
                );
                assert!(prefs.prompt().is_none());
                assert!(app.browser.has_group(&self.first));
                assert!(!app.browser.has_group(&self.second));
                return false;
            }
            (25, _) => {
                assert!(prefs.prompt().is_none());
                return false;
            }
            (31, 0) if managed && app.deck.ready() && app.deck.active == self.second => "Settings",
            (31, 1) if managed && app.settings.open => "Browser settings",
            (31, 2) if managed && prefs.current.is_some() => {
                let status = prefs.current.as_ref().unwrap();
                assert!(!status.inherited && status.selection.managed && status.requires_choice);
                assert!(!prefs.confirm_managed && prefs.prompt().is_none());
                assert!(prefs.trace.is_none() && !prefs.allow_next_trace);
                "Close settings"
            }
            (31, 3) if managed && !app.settings.open => {
                self.answer_step = 0;
                return false;
            }
            (31, _) if managed => return true,
            (32, 0) if app.deck.ready() && app.deck.active == self.first => "Settings",
            (32, 1) if app.settings.open => "Browser settings",
            (32, 2) if prefs.current.is_some() => {
                let status = prefs.current.as_ref().unwrap();
                assert!(status.selection.embedded && !status.inherited);
                assert_eq!(status.summary, "No tabs open");
                assert_eq!(prefs.default.unwrap().label, "Managed browser");
                assert!(prefs.prompt().is_none());
                "Close settings"
            }
            (32, 3) if !app.settings.open => return false,
            (32, _) => return true,
            _ => return false,
        };
        if let Some(&pos) = app.manager.targets.get(hit)
            && self.target.replace(pos) == Some(pos)
        {
            self.target = None;
            self.click(pos);
            self.answer_step += 1;
            eprintln!(
                "Native smoke step {} browser {}",
                self.step, self.answer_step
            );
        }
        true
    }
}
