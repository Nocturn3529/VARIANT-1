use super::*;

impl Smoke {
    pub(super) fn speech_check(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let s = &app.speech;
        assert!(
            s.notice.is_empty(),
            "Speech fixture could not confirm the setting"
        );
        if self.step == 1 && self.output.join("welcome.png").is_file() {
            self.fixture_root();
            self.step = 230;
        }
        let hit = match self.step {
            230 | 240 => "Settings",
            231 | 241 if app.settings.open && !s.busy() && s.voice.is_some() => {
                let voice = s.voice.as_ref().unwrap();
                assert_eq!(voice.provider, "kokoro");
                assert!(voice.available);
                assert_eq!(voice.enabled, self.step == 241);
                "Read replies aloud"
            }
            232 if !s.busy() && s.voice.as_ref().is_some_and(|v| v.enabled) => {
                self.snapshot(ctx, "speech");
                self.step = 233;
                return true;
            }
            233 if self.output.join("speech.png").exists() => "Close settings",
            234 if !app.settings.open => {
                if self.target.replace(app.model.center()) == Some(app.model.center()) {
                    self.target = None;
                    self.click(app.model.center());
                    self.step = 2;
                }
                return true;
            }
            7 | 12
                if app
                    .deck
                    .current()
                    .is_some_and(|c| c.lines.len() == 2 && c.pending.is_none()) =>
            {
                if !s.playing() {
                    return true;
                }
                let second = self.step == 12;
                assert_eq!(
                    &app.deck.active,
                    if second { &self.second } else { &self.first }
                );
                assert_eq!(
                    app.deck.current().unwrap().lines[1].text,
                    if second {
                        "The indigo notebook is here."
                    } else {
                        "The amber notebook is here."
                    }
                );
                if second {
                    return false;
                }
                self.step = 235;
                "Stop speech"
            }
            235 => "Stop speech",
            236 if !s.can_stop() => {
                app.change(None);
                self.step = 8;
                return true;
            }
            13 if app.deck.ready() && app.deck.active == self.first => {
                assert!(!s.can_stop());
                self.step = 240;
                return true;
            }
            242 if !s.busy() && s.voice.as_ref().is_some_and(|v| !v.enabled) => "Close settings",
            243 if !app.settings.open => {
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return true;
            }
            32 if app.deck.ready() && app.deck.active == self.first => {
                if s.busy() {
                    return true;
                }
                assert!(!s.can_stop() && s.voice.as_ref().is_some_and(|v| !v.enabled));
                return false;
            }
            230..=243 => return true,
            _ => return false,
        };
        if let Some(&pos) = app.manager.targets.get(hit)
            && self.target.replace(pos) == Some(pos)
        {
            self.target = None;
            self.click(pos);
            self.step += 1;
            eprintln!("Native smoke step {}", self.step);
        }
        true
    }
}
