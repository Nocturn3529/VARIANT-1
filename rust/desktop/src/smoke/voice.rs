use super::*;

impl Smoke {
    pub(super) fn voice_settings(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let root = self.fixture_root();
        let panel = app.settings.voice.as_deref();
        let state = panel.and_then(|p| p.state());
        let review = panel.and_then(|p| p.review());
        assert!(panel.is_none_or(|p| matches!(p.notice, "" | "Voice setting saved.")));
        let hit = match (self.step, self.answer_step) {
            (_, 0) => "Settings",
            (_, 1) => "Voice settings",
            (_, 2) if state.is_some() => {
                let t = &state.unwrap().tts;
                assert!(!t.enabled && t.channel.available && t.channel.provider == "kokoro");
                assert_eq!(t.speed, if self.step == 32 { 1.25 } else { 1. });
                if self.step == 32 {
                    "Close settings"
                } else {
                    self.snapshot(ctx, "voice");
                    ""
                }
            }
            (13, 3) if root.join("voice.png").is_file() => "Increase voice speed",
            (13, 4) if panel.is_some_and(|p| p.speed == 1.25) => "Review speed",
            (13, 5) if matches!(review, Some(crate::voice::Change::Speed(1.25))) => {
                self.snapshot(ctx, "voice-review");
                ""
            }
            (13, 6) if root.join("voice-review.png").is_file() => "Cancel voice change",
            (13, 7) if review.is_none() && state.is_some_and(|s| s.tts.speed == 1.) => {
                "Review speed"
            }
            (13, 8) if matches!(review, Some(crate::voice::Change::Speed(1.25))) => {
                "Save voice setting"
            }
            (13, 9)
                if state.is_some_and(|s| s.tts.speed == 1.25 && !s.tts.enabled)
                    && panel.is_some_and(|p| !p.notice.is_empty()) =>
            {
                "Close settings"
            }
            (13, 10) | (32, 3) if !app.settings.open && panel.is_none() => return false,
            _ => return true,
        };
        if !hit.is_empty() {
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
        eprintln!("Native smoke step {} voice {}", self.step, self.answer_step);
        true
    }
}
