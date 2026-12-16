use super::super::{permitted, store};
use super::output::{MAX_BYTES, Output, valid_name};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Page {
    pub owner: String,
    pub tab: String,
    pub view: usize,
    pub document: u64,
    pub address: String,
}

pub(super) struct Request<'a> {
    pub view: usize,
    pub document: u64,
    pub main_frame: bool,
    pub user: bool,
    pub front: bool,
    pub page: &'a str,
    pub url: &'a str,
}

fn origin(value: &str) -> Option<String> {
    if value.len() > store::MAX_URL || !permitted(value) {
        return None;
    }
    Some(Url::parse(value).ok()?.origin().ascii_serialization())
}

pub(super) struct Transfer {
    pub id: usize,
    pub bounded: Box<dyn Fn() -> bool>,
    pub stop: Box<dyn Fn()>,
}

type Reply = Box<dyn FnOnce(Option<&Path>)>;
pub(super) struct Decision(Option<Reply>);
impl Decision {
    pub fn new(reply: impl FnOnce(Option<&Path>) + 'static) -> Self {
        Self(Some(Box::new(reply)))
    }
    fn accept(mut self, path: &Path) {
        if let Some(reply) = self.0.take() {
            reply(Some(path))
        }
    }
}
impl Drop for Decision {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            reply(None)
        }
    }
}

pub(super) struct Choice {
    pub value: Rc<Cell<Option<Option<PathBuf>>>>,
    pub dismiss: Option<Box<dyn FnOnce()>>,
}
impl Drop for Choice {
    fn drop(&mut self) {
        if self.value.take().is_none()
            && let Some(end) = self.dismiss.take()
        {
            end()
        }
    }
}

pub(super) struct Offer {
    pub name: String,
    pub source: String,
    decision: Decision,
}

enum Phase {
    Awaiting,
    Review(Offer),
    Choosing(Offer, Choice),
    Writing(Output),
}

struct Job {
    transfer: Transfer,
    phase: Phase,
    since: Instant,
    terminal: Option<bool>,
}

impl Job {
    fn cancel(self) {
        if self.terminal.is_none() && matches!(self.phase, Phase::Awaiting | Phase::Writing(_)) {
            (self.transfer.stop)();
        }
    }
}

#[derive(Default)]
pub(super) struct Gate {
    page: RefCell<Option<Page>>,
    job: RefCell<Option<Job>>,
    status: Cell<Option<&'static str>>,
}

pub(super) enum Display {
    Review(String),
    Choosing,
    Saving,
    Notice(&'static str),
}

impl Gate {
    pub fn bind(&self, next: Option<Page>) {
        if *self.page.borrow() != next {
            self.page.replace(next);
            self.cancel();
        }
    }

    pub fn cancel(&self) {
        self.status.set(None);
        let prior = self.job.take();
        if let Some(job) = prior {
            job.cancel()
        }
    }

    pub fn accept(&self, request: Request<'_>, transfer: Transfer) -> bool {
        let eligible = self.page.borrow().as_ref().is_some_and(|p| {
            p.view == request.view
                && p.document == request.document
                && p.address == request.page
                && request.main_frame
                && request.user
                && request.front
                && origin(request.url).is_some()
        });
        if !eligible || self.job.borrow().is_some() || transfer.id == 0 {
            (transfer.stop)();
            return false;
        }
        self.status.set(None);
        self.job.replace(Some(Job {
            transfer,
            phase: Phase::Awaiting,
            since: Instant::now(),
            terminal: None,
        }));
        true
    }

    pub fn offer(&self, id: usize, url: &str, name: &str, size: i64, decision: Decision) {
        let mut slot = self.job.borrow_mut();
        let Some(job) = slot.as_mut().filter(|job| {
            job.transfer.id == id && matches!(job.phase, Phase::Awaiting) && job.terminal.is_none()
        }) else {
            return;
        };
        let Some(source) = origin(url).filter(|_| size <= MAX_BYTES as i64) else {
            slot.take();
            self.status.set(Some(
                "Download unavailable. Use an HTTP or HTTPS file up to 256 MiB.",
            ));
            return;
        };
        job.phase = Phase::Review(Offer {
            source,
            name: if valid_name(name) { name } else { "download" }.into(),
            decision,
        });
    }

    pub fn display(&self) -> Option<Display> {
        if let Some(s) = self.status.get() {
            return Some(Display::Notice(s));
        }
        match &self.job.borrow().as_ref()?.phase {
            Phase::Awaiting => None,
            Phase::Review(o) => Some(Display::Review(format!("{} from {}", o.name, o.source))),
            Phase::Choosing(_, _) => Some(Display::Choosing),
            Phase::Writing(_) => Some(Display::Saving),
        }
    }

    pub fn review(&self, present: impl FnOnce(&str, &str) -> Option<Choice>) {
        let (id, name, source) = {
            let slot = self.job.borrow();
            let Some(Job {
                transfer,
                phase: Phase::Review(offer),
                terminal: None,
                ..
            }) = &*slot
            else {
                return;
            };
            (transfer.id, offer.name.clone(), offer.source.clone())
        };
        let picker = present(&name, &source);
        let Some(mut job) = self.job.take() else {
            return;
        };
        if job.transfer.id == id
            && job.terminal.is_none()
            && let Phase::Review(offer) = job.phase
        {
            let Some(picker) = picker else { return };
            job.phase = Phase::Choosing(offer, picker);
        }
        self.job.replace(Some(job));
    }

    pub fn completed(&self, id: usize, success: bool) {
        if let Some(job) = self
            .job
            .borrow_mut()
            .as_mut()
            .filter(|job| job.transfer.id == id)
        {
            job.terminal =
                Some(success && job.terminal.is_none() && matches!(job.phase, Phase::Writing(_)));
        }
    }

    pub fn busy(&self) -> bool {
        self.job.borrow().is_some()
    }

    pub fn tick(&self, now: Instant, profile: &Path) {
        let Some(mut job) = self.job.take() else {
            return;
        };
        let expired = now.saturating_duration_since(job.since)
            >= match job.phase {
                Phase::Writing(_) => Duration::from_secs(1800),
                _ => Duration::from_secs(120),
            };
        if expired
            || !(job.transfer.bounded)()
            || matches!(&job.phase, Phase::Writing(out) if !out.within_limit())
        {
            job.cancel();
            self.status.set(Some(
                "Download stopped. The time or size limit was reached.",
            ));
            return;
        }
        if let Some(success) = job.terminal {
            let saved = success
                && match job.phase {
                    Phase::Writing(out) => out.finish().is_ok(),
                    _ => false,
                };
            self.status.set(Some(if saved {
                "Saved locally."
            } else {
                "Could not save. Choose a new file and try again."
            }));
            return;
        }
        if let Phase::Choosing(_, picker) = &mut job.phase
            && let Some(chosen) = picker.value.take()
        {
            picker.dismiss = None;
            let Some(path) = chosen else { return };
            let Ok(out) = Output::prepare(&path, profile) else {
                self.status
                    .set(Some("Choose a new file in an existing local folder."));
                return;
            };
            let staged = out.path().to_owned();
            if let Phase::Choosing(offer, _) = job.phase {
                job.phase = Phase::Writing(out);
                job.since = now;
                self.job.replace(Some(job));
                offer.decision.accept(&staged);
            }
            return;
        }
        self.job.replace(Some(job));
    }
}
