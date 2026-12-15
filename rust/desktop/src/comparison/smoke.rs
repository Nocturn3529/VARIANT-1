use super::{Check, Field, Report, Selection, Source};
#[cfg(test)]
mod tests;
use eframe::egui::{Context, Event, Id, Modifiers, PointerButton, Pos2, Response, ViewportCommand};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(PartialEq, Debug)]
enum Step {
    Start,
    Original,
    OriginalPath,
    Trial,
    TrialPath,
    Form,
    Compare,
    Result,
    Finish,
    Done,
}

pub(super) struct Driver {
    pub paint: crate::smoke::frames::Covered,
    pub standalone: Option<Pos2>,
    pub events: Vec<Event>,
    home: PathBuf,
    started: Instant,
    step: Step,
}

fn matches_fixture(report: &Report) -> bool {
    let rows = [
        ("Live branches", 1, 0),
        ("Chat nodes", 2, 2),
        ("Chat links", 2, 2),
        ("Turns", 1, 1),
    ];
    let warnings = ["Some ownership locks are missing. Make sure all writers are closed."];
    report.extended_branches == 1
        && report.artifacts.is_none()
        && report.original_jobs.is_empty()
        && report.trial_jobs.is_empty()
        && report.original == warnings
        && report.trial == warnings
        && report
            .rows
            .iter()
            .map(|row| (row.label, row.retained, row.added))
            .eq(rows.map(|(label, n, extra)| (label, Some(n), extra)))
}

impl Driver {
    pub fn load() -> Option<Self> {
        if env::var("VARIANT1_NATIVE_SMOKE").as_deref() != Ok("1")
            || env::var("VARIANT1_COMPARE_SMOKE").as_deref() != Ok("1")
        {
            return None;
        }
        let home = PathBuf::from(env::var_os("HOME")?);
        let data = PathBuf::from(env::var_os("VARIANT1_NATIVE_DATA_DIR")?);
        assert!(home.is_absolute() && home.file_name()?.to_str()?.starts_with("variant1-e2e-"));
        assert!(data == home.join("VariantData") && !data.exists());
        assert_eq!(
            fs::read(home.join("comparison/fixture")).unwrap(),
            b"stopped"
        );
        Some(Self::new(home))
    }

    fn new(home: PathBuf) -> Self {
        Self {
            standalone: None,
            paint: Default::default(),
            events: Vec::new(),
            home,
            started: Instant::now(),
            step: Step::Start,
        }
    }

    fn click(&mut self, pos: Pos2) {
        self.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }

    fn select(&mut self, ctx: &Context, field: Field) {
        let edit = ctx
            .read_response(Id::unique(field))
            .expect("comparison folder input");
        self.click(edit.rect.center());
    }

    fn paste(&mut self, path: &Path) {
        self.events
            .push(Event::Paste(path.to_str().unwrap().into()));
    }

    fn snapshot(ctx: &Context, path: PathBuf) {
        assert!(!path.exists());
        ctx.request_screenshot(move |pixels| {
            image::save_buffer(
                &path,
                pixels.as_raw(),
                pixels.width() as u32,
                pixels.height() as u32,
                image::ColorType::Rgba8,
            )
            .expect("save comparison capture");
        });
    }

    pub fn tick(&mut self, button: &Response, selection: &Selection, check: &Check) {
        let ctx = &button.ctx;
        if ctx.current_pass_index() != 0 {
            return;
        }
        assert!(
            self.started.elapsed() < Duration::from_secs(70),
            "comparison stalled at {:?}",
            self.step
        );
        ctx.request_repaint_after(Duration::from_millis(45));
        let out = self.home.join("comparison");
        let original = self.home.join("Original");
        let trial = self.home.join("Trial 東京");
        if !matches!(self.step, Step::Result | Step::Finish | Step::Done) {
            assert!(!check.running() && check.result.is_none());
        }
        match self.step {
            Step::Start => {
                assert!(!button.enabled() && selection.source.is_none());
                self.click(self.standalone.expect("standalone option"));
                self.step = Step::Original;
            }
            Step::Original if selection.source == Some(Source::Standalone) => {
                self.select(ctx, Field::Original);
                self.step = Step::OriginalPath;
            }
            Step::OriginalPath if ctx.memory(|m| m.has_focus(Id::unique(Field::Original))) => {
                self.paste(&original);
                self.step = Step::Trial;
            }
            Step::Trial if Path::new(&selection.original) == original => {
                self.select(ctx, Field::Trial);
                self.step = Step::TrialPath;
            }
            Step::TrialPath if ctx.memory(|m| m.has_focus(Id::unique(Field::Trial))) => {
                self.paste(&trial);
                self.step = Step::Form;
            }
            Step::Form if button.enabled() => {
                let request = selection.request().unwrap();
                assert_eq!(request.source, Source::Standalone);
                assert_eq!(request.original, original);
                assert_eq!(request.trial, trial);
                Self::snapshot(ctx, out.join("comparison-form.png"));
                self.step = Step::Compare;
            }
            Step::Compare if out.join("comparison-form.png").is_file() => {
                assert!(button.enabled());
                self.click(button.rect.center());
                self.step = Step::Result;
            }
            Step::Result if check.running() => assert!(button.clicked() || !button.enabled()),
            Step::Result if check.result.is_some() => {
                assert!(
                    check
                        .result
                        .as_ref()
                        .is_some_and(|v| v.as_ref().is_ok_and(matches_fixture)),
                    "unexpected offline comparison result"
                );
                Self::snapshot(ctx, out.join("comparison-report.png"));
                self.step = Step::Finish;
            }
            Step::Finish if out.join("comparison-report.png").is_file() => {
                fs::write(out.join("checked"), "compared").unwrap();
                self.step = Step::Done;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => (),
        }
    }
}
