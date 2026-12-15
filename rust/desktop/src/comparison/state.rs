use crate::host::compare::{Failure, Report, Request, Source};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Selection {
    pub source: Option<Source>,
    pub original: String,
    pub trial: String,
    pub verify_artifacts: bool,
}

pub(super) fn sources() -> &'static [(Source, &'static str)] {
    &[
        (Source::Electron, "Installed Electron"),
        #[cfg(not(feature = "bundled"))]
        (Source::Development, "Development checkout"),
        (Source::Standalone, "Standalone"),
    ]
}

fn folder(input: &str) -> Option<&Path> {
    let path = Path::new(input);
    if input.trim() != input || !path.is_absolute() || path.parent().is_none()
        || input.chars().any(|c| c.is_control() || matches!(c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        || input.split(std::path::is_separator).any(|part| matches!(part, "." | ".."))
    {
        return None;
    }
    #[cfg(windows)]
    if !matches!(input.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
        || input[2..].contains(':')
    {
        return None;
    }
    #[cfg(not(windows))]
    if input.starts_with("//") {
        return None;
    }
    Some(path)
}

impl Selection {
    pub fn change_source(&mut self, source: Source) {
        if self.source != Some(source) {
            self.source = Some(source);
            self.original.clear();
            self.verify_artifacts = false;
        }
    }

    pub fn request(&self) -> Result<Request, &'static str> {
        let source = self
            .source
            .filter(|s| sources().iter().any(|(item, _)| item == s))
            .ok_or("Choose the type of the original profile.")?;
        let original = if source == Source::Development {
            PathBuf::new()
        } else {
            folder(&self.original)
                .ok_or("Enter the full local path to the original profile.")?
                .to_owned()
        };
        let trial = folder(&self.trial).ok_or("Enter the full local path to the trial copy.")?;
        if !original.as_os_str().is_empty()
            && (trial.starts_with(&original) || original.starts_with(trial))
        {
            return Err("Choose separate folders. Neither folder can contain the other.");
        }
        Ok(Request {
            source,
            original,
            trial: trial.to_owned(),
            verify_artifacts: self.verify_artifacts,
        })
    }
}

pub(super) type ResultData = Result<Report, Failure>;
pub(super) type Operation = fn(Request, Arc<AtomicBool>) -> ResultData;

struct Job {
    cancelled: Arc<AtomicBool>,
    task: JoinHandle<ResultData>,
}

#[derive(Default)]
pub(super) struct Check {
    job: Option<Job>,
    pub result: Option<ResultData>,
}

impl Check {
    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    pub fn stopping(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.cancelled.load(Ordering::Acquire))
    }

    pub fn begin(&mut self, selection: &Selection, run: Operation) {
        if self.running() {
            return;
        }
        self.result = None;
        let Ok(request) = selection.request() else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        match thread::Builder::new()
            .name("profile-comparison".into())
            .spawn(move || run(request, flag))
        {
            Ok(task) => self.job = Some(Job { cancelled, task }),
            Err(_) => {
                self.result = Some(Err(Failure {
                    message: "Could not start the comparison.",
                }))
            }
        }
    }

    pub fn cancel(&self) {
        if let Some(job) = &self.job {
            job.cancelled.store(true, Ordering::Release);
        }
    }

    pub fn poll(&mut self) {
        if self.job.as_ref().is_some_and(|job| job.task.is_finished())
            && let Some(job) = self.job.take()
        {
            let value = job.task.join().unwrap_or(Err(Failure {
                message: "The comparison did not finish.",
            }));
            self.result = Some(if job.cancelled.load(Ordering::Acquire) {
                Err(Failure {
                    message: "Comparison cancelled. Select Compare to check again.",
                })
            } else {
                value
            });
        }
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.cancel();
        if let Some(job) = self.job.take() {
            let _ = job.task.join();
        }
    }
}
