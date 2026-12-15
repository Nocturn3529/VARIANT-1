use disk::{Node, Page};
use eframe::egui::{self, Button, Context, Modal, ScrollArea, TextEdit, Ui};
use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

mod disk;
#[cfg(test)]
mod tests;

#[cfg(test)]
impl Browser {
    pub(crate) fn verified(path: &str) -> Self {
        let (tx, result) = mpsc::channel();
        assert!(tx.send(Ok(Reply::Verified)).is_ok());
        Self {
            job: Some(Job {
                path: path.into(),
                started: Instant::now(),
                result,
            }),
            ..Self::new(path)
        }
    }
}

const WAIT: Duration = Duration::from_secs(15);
const UNAVAILABLE: &str =
    "Couldn’t verify this folder. Check the path and access, then open it again.";

enum Request {
    List(Option<Node>),
    Choose(Node),
}

enum Reply {
    Listed(Page),
    Verified,
}

struct Job {
    path: String,
    started: Instant,
    result: mpsc::Receiver<io::Result<Reply>>,
}

pub(crate) enum Decision {
    Pending,
    Cancel,
    Selected(String),
}

pub(crate) struct Browser {
    input: String,
    page: Option<Page>,
    job: Option<Job>,
    error: &'static str,
    focus: bool,
}

impl Browser {
    pub fn new(input: &str) -> Self {
        Self {
            input: input.into(),
            page: None,
            job: None,
            error: "",
            focus: true,
        }
    }

    fn clear(&mut self) {
        self.page = None;
        self.job = None;
        self.error = "";
    }

    fn start(&mut self, ctx: &Context, path: String, request: Request) {
        if self.job.is_some() || !disk::valid(&path) {
            return;
        }
        static BUSY: AtomicBool = AtomicBool::new(false);
        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release);
            }
        }
        if BUSY.swap(true, Ordering::Acquire) {
            self.error = "A previous folder check is still running. Wait before trying again.";
            return;
        }
        let permit = Permit;
        self.input = path.clone();
        self.clear();
        let (tx, result) = mpsc::channel();
        let context = ctx.clone();
        let work = std::thread::Builder::new().spawn(move || {
            let reply = match request {
                Request::List(expected) => disk::inspect(&path, expected).map(Reply::Listed),
                Request::Choose(expected) => {
                    disk::verify(&path, expected).map(|()| Reply::Verified)
                }
            };
            drop(permit);
            if tx.send(reply).is_ok() {
                context.request_repaint();
            }
        });
        if work.is_ok() {
            self.job = Some(Job {
                path: self.input.clone(),
                started: Instant::now(),
                result,
            });
            ctx.request_repaint_after(WAIT);
        } else {
            self.error = UNAVAILABLE;
        }
    }

    fn poll(&mut self) -> bool {
        let Some(job) = self.job.take() else {
            return false;
        };
        if job.path != self.input {
            return false;
        }
        if job.started.elapsed() >= WAIT {
            self.error = "The folder check timed out. Check the location before trying again.";
            return false;
        }
        match job.result.try_recv() {
            Ok(Ok(Reply::Verified)) => return true,
            Ok(Ok(Reply::Listed(page))) => self.page = Some(page),
            Err(mpsc::TryRecvError::Empty) => self.job = Some(job),
            _ => self.error = UNAVAILABLE,
        }
        false
    }

    fn listing(&self, ui: &mut Ui) -> Option<(String, Request)> {
        let page = self.page.as_ref()?;
        if page.omitted {
            ui.weak("Some entries are unavailable. You can enter the full path.");
        }
        if page.folders.is_empty() {
            ui.weak("No subfolders to show.");
            return None;
        }
        let height = ui.spacing().interact_size.y.max(24.);
        let width = ui.available_width() - 14.;
        let mut next = None;
        ScrollArea::vertical()
            .id_salt(("folders", &self.input))
            .max_height((ui.ctx().content_rect().height() - 277.).clamp(60., 300.))
            .show_rows(ui, height, page.folders.len(), |ui, rows| {
                for index in rows {
                    let (name, node) = &page.folders[index];
                    let selected = ui
                        .add_sized(
                            [width, height],
                            Button::new(name.as_str()).truncate().frame(false),
                        )
                        .on_hover_text(name);
                    if selected.clicked()
                        && let Some(path) = Path::new(&self.input).join(name).to_str()
                    {
                        next = Some((path.to_owned(), Request::List(Some(*node))));
                    }
                }
            });
        next
    }

    pub fn show(&mut self, ctx: &Context, title: &str, profile: bool) -> Decision {
        let chosen = self.poll();
        let busy = self.job.is_some() || chosen;
        let mut request = None;
        let mut cancel = false;
        let modal = Modal::new(egui::Id::unique("directory-picker")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 80.).clamp(260., 490.));
            ui.heading(title);
            #[cfg(target_os = "linux")]
            ui.weak("Opening a mounted folder may contact its storage provider.");
            ui.add_enabled_ui(!busy, |ui| {
                let label = ui.label("Full folder path");
                let input = ui
                    .add(
                        TextEdit::singleline(&mut self.input)
                            .desired_width(f32::INFINITY)
                            .hint_text(if cfg!(windows) {
                                r"C:\Projects"
                            } else {
                                "/home/user/Projects"
                            }),
                    )
                    .labelled_by(label.id)
                    .on_hover_text(&self.input);
                if self.focus {
                    input.request_focus();
                    self.focus = false;
                }
                if input.changed() {
                    self.clear()
                }
                let valid = disk::valid(&self.input);
                let parent = Path::new(&self.input).parent().and_then(Path::to_str);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            valid,
                            Button::new(if self.page.is_some() {
                                "Refresh"
                            } else {
                                "Open"
                            }),
                        )
                        .clicked()
                    {
                        request = Some((self.input.clone(), Request::List(None)));
                    }
                    if ui
                        .add_enabled(valid && parent.is_some(), Button::new("Up"))
                        .clicked()
                        && let Some(path) = parent
                    {
                        request = Some((path.to_owned(), Request::List(None)));
                    }
                    if ui
                        .add_enabled(
                            self.page.is_some() && (!profile || parent.is_some()),
                            Button::new("Use folder"),
                        )
                        .clicked()
                        && let Some(page) = &self.page
                    {
                        request = Some((self.input.clone(), Request::Choose(page.node)));
                    }
                });
                if !self.input.is_empty() && !valid {
                    ui.weak("Enter the full path to a folder without links or .. components.");
                } else if profile && valid && parent.is_none() {
                    ui.weak("Choose a profile inside this folder.");
                }
            });
            ui.horizontal_wrapped(|ui| {
                cancel = ui.button("Cancel").clicked();
                if busy {
                    ui.weak("Checking folder…");
                }
            });
            if !self.error.is_empty() {
                ui.label(self.error);
            }
            if let Some(next) = self.listing(ui) {
                request = Some(next);
            }
        });
        if cancel || modal.should_close() {
            return Decision::Cancel;
        }
        if chosen {
            return Decision::Selected(self.input.clone());
        }
        if let Some((path, operation)) = request {
            self.start(ctx, path, operation)
        }
        Decision::Pending
    }
}
