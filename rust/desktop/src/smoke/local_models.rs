use super::*;
use crate::local_models::{Action, prewarm::State};

impl Smoke {
    pub(super) fn engine(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let root = self.fixture_root();
        let library = app.settings.local.as_ref();
        let engine = library.and_then(|l| l.engine.as_ref());
        let data = engine.and_then(|p| p.data.as_ref());
        assert!(engine.is_none_or(|e| e.notice.is_none()));
        let hit = match (self.step, self.answer_step) {
            (_, 0) => "Settings",
            (_, 1) => "Local models",
            (_, 2) if library.is_some_and(|l| !l.busy()) => "Engine settings",
            (_, 3) if data.is_some() => {
                let status = data.unwrap();
                assert!(status.job.is_none() && !status.running && !status.installed);
                assert_eq!(status.action(), Some(crate::engine::Action::Install));
                if self.step == 32 {
                    "Close settings"
                } else {
                    self.snapshot(ctx, "engine");
                    ""
                }
            }
            (13, 4) if root.join("engine.png").exists() => "Review engine install",
            (13, 5) if engine.is_some_and(|p| p.review().is_some()) => {
                self.snapshot(ctx, "engine-review");
                ""
            }
            (13, 6) if root.join("engine-review.png").exists() => "Back from engine review",
            (13, 7) if engine.is_some_and(|p| p.review().is_none()) => "Back to local models",
            (13, 8) if engine.is_none() && library.is_some_and(|l| !l.busy()) => "Close settings",
            (13, 9) | (32, 4) if !app.settings.open && library.is_none() => return false,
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
        eprintln!(
            "Native smoke step {} engine {}",
            self.step, self.answer_step
        );
        true
    }

    pub(super) fn local_models(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let root = self.fixture_root();
        let models = root.parent().unwrap().join("models/user");
        let library = app.settings.local.as_ref();
        let data = library.and_then(|p| p.data.as_ref());
        let review = library.and_then(|p| p.review());
        let startup = library.and_then(|p| p.startup.as_deref());
        let target = data.and_then(|d| {
            d.models
                .iter()
                .position(|m| m.path.ends_with("Indigo.gguf"))
        });
        let load = format!("Load model {}", target.unwrap_or_default());
        let selected = |name: &str, ready: bool| {
            data.is_some_and(|d| d.current.ends_with(name) && d.ready == ready)
        };
        let hit = match (self.step, self.answer_step) {
            (_, 0) => "Settings",
            (_, 1) => "Local models",
            (_, 2) if data.is_some() => {
                let d = data.unwrap();
                assert!(d.managed && !d.read_only && !d.ready);
                assert_eq!(d.models.len(), 2);
                assert!(target.is_some());
                if self.step == 32 {
                    assert!(selected("Indigo.gguf", false));
                    "Close settings"
                } else {
                    assert!(selected("Amber.gguf", false));
                    self.snapshot(ctx, "local-models");
                    ""
                }
            }
            (13, 3) if root.join("local-models.png").exists() => &load,
            (13, 4) if review.is_some() => "Cancel local model change",
            (13, 5) if review.is_none() => &load,
            (13, 6) if matches!(review, Some(Action::Load(_))) => {
                self.snapshot(ctx, "load-model");
                let file = models.join("Indigo.gguf");
                assert_eq!(file.canonicalize().unwrap(), file);
                assert_eq!(std::fs::read(&file).unwrap(), b"fixture");
                std::fs::write(file, b"updated fixture").unwrap();
                ""
            }
            (13, 7) if root.join("load-model.png").exists() => "Confirm local model change",
            (13, 8)
                if review.is_none()
                    && selected("Amber.gguf", false)
                    && data.is_some_and(|d| d.models[target.unwrap()].bytes == 15) =>
            {
                &load
            }
            (13, 9) if review.is_some() => "Confirm local model change",
            (13, 10) if selected("Indigo.gguf", true) => "Eject local model",
            (13, 11) if review == Some(Action::Eject) => "Cancel local model change",
            (13, 12) if review.is_none() && selected("Indigo.gguf", true) => "Eject local model",
            (13, 13) if review == Some(Action::Eject) => "Confirm local model change",
            (13, 14) if selected("Indigo.gguf", false) => "Local startup",
            (13, 15) if matches!(startup, Some(State::Review(_))) => {
                let Some(State::Review(plan)) = startup else {
                    unreachable!()
                };
                assert!(!plan.enabled && plan.projector.is_empty());
                assert!(std::path::Path::new(&plan.model).ends_with("Indigo.gguf"));
                assert!(
                    std::path::Path::new(&plan.binary).ends_with(if cfg!(windows) {
                        "llama-server.exe"
                    } else {
                        "llama-server"
                    })
                );
                self.snapshot(ctx, "startup-review");
                ""
            }
            (13, 16) if root.join("startup-review.png").exists() => "Cancel startup review",
            (13, 17)
                if startup.is_none()
                    && selected("Indigo.gguf", false)
                    && library
                        .and_then(|l| l.notice)
                        .is_some_and(|s| s.starts_with("Review cancelled.")) =>
            {
                "Close settings"
            }
            (13, 18) | (32, 3) if !app.settings.open && library.is_none() => return false,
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
        eprintln!("Native smoke step {} model {}", self.step, self.answer_step);
        true
    }
}
