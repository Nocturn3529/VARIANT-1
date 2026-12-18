use super::{Check, Field, Report, Selection, Source};
#[cfg(test)]
mod tests;
mod transfer;
use eframe::egui::{
    Align, Context, Event, Id, Modifiers, PointerButton, Pos2, Response, Ui, ViewportCommand,
};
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
    Verify,
    Form,
    Compare,
    Result,
    Report,
    ScrollFiles,
    Files,
    ScrollJobs,
    Jobs,
    Finish,
    Done,
}

pub(super) struct Driver {
    pub paint: crate::smoke::frames::Covered,
    pub standalone: Option<Pos2>,
    pub verification: Option<Pos2>,
    pub events: Vec<Event>,
    verify: bool,
    home: PathBuf,
    started: Instant,
    step: Step,
}

const LOCKS: &str = "Some ownership locks are missing. Make sure all writers are closed.";

fn receipt(report: &Report, verify: bool) -> Option<String> {
    let rows = [
        ("Live branches", 1, 0),
        ("Chat nodes", 2, 2),
        ("Chat links", 2, 2),
        ("Turns", 1, 1),
    ];
    if report.extended_branches != 1
        || !report.original_jobs.is_empty()
        || report.original != [LOCKS]
        || !report
            .rows
            .iter()
            .map(|row| (row.label, row.retained, row.added))
            .eq(rows.map(|(label, n, extra)| (label, Some(n), extra)))
    {
        return None;
    }
    if verify {
        transfer::receipt(report)
    } else {
        (report.artifacts.is_none() && report.trial_jobs.is_empty() && report.trial == [LOCKS])
            .then(|| "compared".to_owned())
    }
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
        let verify = match fs::read(home.join("comparison/fixture"))
            .unwrap()
            .as_slice()
        {
            b"stopped" => false,
            b"stopped+artifacts" => true,
            _ => panic!("invalid comparison fixture"),
        };
        Some(Self::new(home, verify))
    }

    fn new(home: PathBuf, verify: bool) -> Self {
        Self {
            standalone: None,
            verification: None,
            verify,
            paint: Default::default(),
            events: Vec::new(),
            home,
            started: Instant::now(),
            step: Step::Start,
        }
    }

    pub fn reveal(&mut self, ui: &Ui, edge: Align) {
        let step = match (&self.step, edge) {
            (Step::ScrollFiles, Align::TOP) => Step::Files,
            (Step::ScrollJobs, Align::BOTTOM)
                if self.home.join("comparison/comparison-files.png").is_file() =>
            {
                Step::Jobs
            }
            _ => return,
        };
        ui.scroll_to_cursor(Some(edge));
        self.step = step;
        ui.ctx().request_repaint();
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

    fn checked(&self, check: &Check) -> String {
        check
            .result
            .as_ref()
            .and_then(|v| v.as_ref().ok())
            .and_then(|r| receipt(r, self.verify))
            .expect("unexpected offline comparison result")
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
        if matches!(
            self.step,
            Step::Start
                | Step::Original
                | Step::OriginalPath
                | Step::Trial
                | Step::TrialPath
                | Step::Verify
                | Step::Form
                | Step::Compare
        ) {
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
                self.step = if self.verify {
                    Step::Verify
                } else {
                    Step::Form
                };
            }
            Step::Verify if button.enabled() => {
                assert!(!selection.verify_artifacts);
                self.click(self.verification.expect("file verification checkbox"));
                self.step = Step::Form;
            }
            Step::Form if button.enabled() && selection.verify_artifacts == self.verify => {
                let request = selection.request().unwrap();
                assert_eq!(request.verify_artifacts, self.verify);
                assert_eq!(request.source, Source::Standalone);
                assert_eq!(request.original, original);
                assert_eq!(request.trial, trial);
                Self::snapshot(ctx, out.join("comparison-form.png"));
                self.step = Step::Compare;
            }
            Step::Compare if out.join("comparison-form.png").is_file() => {
                assert!(button.enabled());
                assert_eq!(selection.verify_artifacts, self.verify);
                self.click(button.rect.center());
                self.step = Step::Result;
            }
            Step::Result if check.running() => assert!(button.clicked() || !button.enabled()),
            Step::Result if check.result.is_some() => {
                self.checked(check);
                Self::snapshot(ctx, out.join("comparison-report.png"));
                self.step = if self.verify {
                    Step::Report
                } else {
                    Step::Finish
                };
            }
            Step::Report if out.join("comparison-report.png").is_file() => {
                self.step = Step::ScrollFiles;
            }
            Step::Files => {
                Self::snapshot(ctx, out.join("comparison-files.png"));
                self.step = Step::ScrollJobs;
            }
            Step::Jobs => {
                Self::snapshot(ctx, out.join("comparison-jobs.png"));
                self.step = Step::Finish;
            }
            Step::Finish
                if out
                    .join(if self.verify {
                        "comparison-jobs.png"
                    } else {
                        "comparison-report.png"
                    })
                    .is_file() =>
            {
                fs::write(out.join("checked"), self.checked(check)).unwrap();
                self.step = Step::Done;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => (),
        }
    }
}
