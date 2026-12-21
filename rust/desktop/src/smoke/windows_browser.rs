use super::*;
use eframe::egui::Key;

impl Smoke {
    pub(super) fn windows_browser(&mut self, app: &mut Desktop, ctx: &Context, port: u16) {
        let origin = format!("http://127.0.0.1:{port}");
        let one = format!("{origin}/one");
        let two = format!("{origin}/two");
        let next = format!("{origin}/next");
        let other = format!("{origin}/other");
        let panel = &app.browser;
        let view = &panel.probe;
        let loaded = |url: &str, title: &str| panel.smoke_loaded(&app.deck.active, url, title);
        let blank = |count| view.count == count && view.url.is_empty() && panel.smoke_hidden();
        if !app.deck.ready() {
            return;
        }
        assert_ne!(
            view.title, "Wrong storage",
            "Unexpected localStorage across tabs or chats"
        );
        assert!(
            view.error.is_none(),
            "Browser error at step {}: {:?}",
            self.answer_step,
            view.error
        );
        let step = self.answer_step;
        let action = match step {
            0 => {
                assert_eq!(app.deck.active, self.first);
                assert!(panel.smoke_hidden());
                "Browser"
            }
            1 if blank(1) => "Address",
            2 => {
                self.input.push(Event::Text(one));
                ""
            }
            3 => "Go",
            4 if loaded(&one, "First") => "New browser tab",
            5 if blank(2) => "Address",
            6 => {
                self.input.push(Event::Text(two));
                ""
            }
            7 => {
                self.key(Key::Enter);
                ""
            }
            8 if loaded(&two, "Shared") && self.capture_ready() => {
                assert_eq!(view.count, 2);
                self.snapshot(ctx, "browser-tabs");
                ""
            }
            9 if self.output.join("browser-tabs.png").is_file() => {
                assert!(panel.smoke_anchor(&self.first, "#follow"));
                ""
            }
            10 if loaded(&next, "History") => "Back",
            11 if loaded(&two, "Shared") => "Forward",
            12 if loaded(&next, "History") => "Reload",
            13 if loaded(&next, "Reloaded") => "Tab 0",
            14 if loaded(&one, "First") => "Tab 1",
            15 if loaded(&next, "Reloaded") => "Close tab 0",
            16 if loaded(&next, "Reloaded") && view.count == 1 => "Settings",
            17 if app.settings.open => {
                assert!(panel.smoke_hidden());
                "Close settings"
            }
            18 if loaded(&next, "Reloaded") => "Hide right panel",
            19 if panel.smoke_hidden() => "Show right panel",
            20 if loaded(&next, "Reloaded") => {
                app.change(Some(&self.second));
                ""
            }
            21 if app.deck.active == self.second => {
                assert!(panel.smoke_hidden());
                if !panel.open { "Browser" } else { "" }
            }
            22 if blank(1) => "Address",
            23 => {
                self.input.push(Event::Text(other));
                ""
            }
            24 => "Go",
            25 if loaded(&other, "Isolated") => {
                app.change(Some(&self.first));
                ""
            }
            26 if app.deck.active == self.first && loaded(&next, "Reloaded") => {
                assert_eq!(view.count, 1);
                assert!(panel.smoke_anchor(&self.first, "#decline"));
                ""
            }
            27 if view.offer("decline.txt", &origin) => "Cancel",
            28 if view.finished(true) => "Done",
            29 if view.target("Done").is_none() => {
                assert!(panel.smoke_anchor(&self.first, "#cancel"));
                ""
            }
            30 if view.offer("cancel.txt", &origin) => "Save…",
            31 if view.saving(512 * 1024) && self.capture_ready() => {
                self.snapshot(ctx, "download-progress");
                ""
            }
            32 if self.output.join("download-progress.png").is_file()
                && view.saving(512 * 1024) =>
            {
                "Cancel"
            }
            33 if view.finished(true) => "Done",
            34 if view.target("Done").is_none() => {
                assert!(panel.smoke_anchor(&self.first, "#complete"));
                ""
            }
            35 if view.offer("complete.txt", &origin) => "Save…",
            36 if view.finished(false) && self.capture_ready() => {
                self.snapshot(ctx, "download-finished");
                ""
            }
            37 if self.output.join("download-finished.png").is_file() => "Done",
            38 if view.target("Done").is_none() => "Close tab 0",
            39 if blank(1) => "Browser",
            40 if !panel.open && panel.smoke_hidden() => {
                self.step = 21;
                return;
            }
            _ => return,
        };
        if !action.is_empty() {
            let Some(pos) = app
                .browser
                .probe
                .target(action)
                .or_else(|| app.manager.targets.get(action).copied())
            else {
                return;
            };
            if self.target.replace(pos) != Some(pos) {
                return;
            }
            self.target = None;
            if action == "Save…" {
                let name = if self.answer_step == 30 {
                    "cancel.txt"
                } else {
                    "complete.txt"
                };
                app.browser.probe.save_to(&self.output, name);
            }
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} Windows browser {}",
            self.step, self.answer_step
        );
    }
}
