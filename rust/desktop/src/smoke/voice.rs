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
        let keys = state.and_then(|settings| settings.credentials.as_ref());
        let source = !cfg!(feature = "bundled");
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
                "Speech keys"
            }
            (13, 10) if panel.is_some_and(|p| p.show_keys) && self.capture_ready() => {
                let list = keys.expect("speech key access");
                assert_eq!(list.access, source);
                assert!(list.items.iter().all(|row| !row.stored));
                assert_eq!(list.items.is_empty(), !source);
                self.snapshot(ctx, "speech-keys");
                ""
            }
            (13, 11) if root.join("speech-keys.png").exists() => {
                if source {
                    "Transcription openai Add key…"
                } else {
                    "Service keys"
                }
            }
            (13, 12)
                if source
                    && let Some(crate::voice::Change::Credential(edit)) = review
                    && self.capture_ready() =>
            {
                assert_eq!(edit.target.destination, "https://api.openai.com/v1");
                assert!(!edit.clear && panel.unwrap().key.is_empty());
                self.snapshot(ctx, "speech-key-review");
                ""
            }
            (13, 13) if root.join("speech-key-review.png").exists() => "Cancel speech key",
            (13, 14) if review.is_none() && panel.is_some_and(|p| p.key.is_empty()) => {
                "Service keys"
            }
            (13, 12 | 15)
                if panel.is_none()
                    && app.settings.service_inventory() == Some((source, false))
                    && self.capture_ready() =>
            {
                self.snapshot(ctx, "service-keys");
                ""
            }
            (13, 13) if !source && root.join("service-keys.png").exists() => "Close settings",
            (13, 16) if source && root.join("service-keys.png").exists() => {
                "models huggingface Add…"
            }
            (13, 17)
                if app.settings.service_inventory() == Some((true, true))
                    && self.capture_ready() =>
            {
                self.snapshot(ctx, "service-key-review");
                ""
            }
            (13, 18) if root.join("service-key-review.png").exists() => "Cancel",
            (13, 19) if app.settings.service_inventory() == Some((true, false)) => "Close settings",
            (13, 14 | 20) | (32, 3) if !app.settings.open && panel.is_none() => return false,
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
