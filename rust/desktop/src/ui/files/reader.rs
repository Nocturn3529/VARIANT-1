//! A snapshot of the selected file. No editor, OS viewer or web view is
//! created by moving the selection. The only handoff is an explicit Open.
use super::*;
use crate::workbench::{Selection, Tab};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Instant,
};

mod layout;
#[cfg(all(test, target_os = "macos"))]
mod tests;
mod text_view;

enum Content {
    Text(text_view::Text),
    Image(picture::Picture),
}

type ResultPage = Result<Content, String>;

#[derive(Default)]
enum Page {
    #[default]
    Empty,
    Waiting(Instant),
    Reading(Receiver<ResultPage>),
    Ready(ResultPage),
    Pdf(pdf::Preview),
}

enum Source {
    Saved(Selection),
    Tab {
        path: PathBuf,
        id: uuid::Uuid,
        dirty: bool,
    },
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Self::Saved(item) => item.relative(),
            Self::Tab { path, .. } => path,
        }
    }

    fn edit(&self, workspace: &Workspace) -> Option<Action> {
        match self {
            Self::Tab { id, .. } => {
                let index = workspace.tabs.iter().position(|t| t.id == *id)?;
                Some(Action::Select(Some(index)))
            }
            // The listing may have been reordered or replaced since the worker started.
            Self::Saved(item) => {
                let (branch, i) = workspace.locate(item.relative())?;
                let now = workspace.selection(&item.owner, branch, i)?;
                (now == *item).then_some(Action::Tree(branch, i))
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Reader {
    source: Option<Source>,
    page: Page,
    layout: layout::Split,
}

impl Reader {
    pub(super) fn select(&mut self, file: Selection, workspace: &Workspace) {
        if let Some(tab) = workspace
            .tabs
            .iter()
            .find(|tab| tab.path == file.relative() && tab.dirty())
        {
            self.tab(tab);
            return;
        }
        self.source = Some(Source::Saved(file));
        // Arrowing through a long list should not start a decoder for every row.
        self.page = Page::Waiting(Instant::now());
    }

    pub(super) fn tab(&mut self, tab: &Tab) {
        self.source = Some(Source::Tab {
            path: tab.path.clone(),
            id: tab.id,
            dirty: tab.dirty(),
        });
        self.page = Page::Ready(Ok(Content::Text(text_view::Text::new(
            &tab.path,
            tab.draft.clone(),
        ))));
    }

    pub(super) fn follow(&mut self, state: &Workspace, owner: &Owner) {
        if let Some(tab) = state.current() {
            self.tab(tab);
        } else if let Some(path) = &state.selected
            && let Some((branch, i)) = state.locate(path)
            && let Some(item) = state.selection(owner, branch, i)
        {
            self.select(item, state);
        }
    }

    pub(super) fn selected(&self) -> Option<&Path> {
        self.source.as_ref().map(Source::path)
    }

    pub(super) fn split(&mut self, ui: &mut Ui) -> (Option<Rect>, Rect) {
        self.layout.split(ui, self.source.is_some())
    }

    fn poll(&mut self, ui: &Ui) {
        match &self.page {
            Page::Waiting(start) => {
                let delay = Duration::from_millis(80).saturating_sub(start.elapsed());
                if !delay.is_zero() {
                    ui.ctx().request_repaint_after(delay);
                    return;
                }
                let Some(Source::Saved(file)) = &self.source else {
                    return;
                };
                let file = file.clone();
                let ctx = ui.ctx().clone();
                if file.name().to_ascii_lowercase().ends_with(".pdf") {
                    self.page = Page::Pdf(pdf::Preview::new(file, ctx));
                } else {
                    let (sender, rx) = mpsc::channel();
                    let spawn = std::thread::Builder::new()
                        .name("file-preview".into())
                        .spawn(move || {
                            let result = read(&file);
                            if sender.send(result).is_ok() {
                                ctx.request_repaint();
                            }
                        });
                    self.page = if spawn.is_ok() {
                        Page::Reading(rx)
                    } else {
                        Page::Ready(Err("Couldn't start the file preview.".into()))
                    };
                }
            }
            Page::Reading(rx) => {
                self.page = Page::Ready(match rx.try_recv() {
                    Ok(page) => page,
                    Err(TryRecvError::Empty) => return,
                    Err(TryRecvError::Disconnected) => {
                        Err("Couldn't finish reading this file.".into())
                    }
                });
            }
            _ => {}
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        state: &Workspace,
        manager: Option<&mut Manager>,
    ) -> Option<Intent> {
        self.poll(ui);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.), Sense::hover());
        let close = Rect::from_center_size(bar.right_center() - vec2(12., 0.), Vec2::splat(24.));
        if tool(ui, "Close preview", close, Icon::Close, false).clicked() {
            return Some(Intent::Toggle);
        }
        let mut right = close.left();
        if self.source.is_some() && self.layout.can_expand() {
            let toggle = close.translate(vec2(-25., 0.));
            let label = if self.layout.large {
                "Restore preview"
            } else {
                "Expand preview"
            };
            if tool(ui, label, toggle, Icon::Resize, self.layout.large).clicked() {
                self.layout.large = !self.layout.large;
            }
            right = toggle.left();
        }
        if let Some(manager) = manager
            && matches!(self.page, Page::Ready(Ok(Content::Text(_))))
            && let Some(source) = &self.source
        {
            let action = source.edit(state);
            let slot = Rect::from_min_size(pos2(right - 48., bar.top() + 3.), vec2(44., 22.));
            let mut control = sub(ui, slot, "edit preview");
            if action.is_none() {
                control.disable();
            }
            let open = control
                .place(slot, Button::new(RichText::new("Open").size(11.)))
                .on_hover_text("Open in editor")
                .on_disabled_hover_text("Refresh Files and select this file again.");
            manager.watch("Open preview in editor", &open);
            if open.clicked() {
                return action.map(Intent::Browse);
            }
            right = slot.left();
        }
        fit_font(
            ui.painter(),
            bar.with_max_x(right),
            "Preview",
            semibold(12.),
            PAPER,
        );
        ui.painter()
            .hline(bar.x_range(), bar.bottom() - 0.5, (1., SOFT_LINE));
        let Some(source) = &self.source else {
            ui.weak("Select a file to preview it here.");
            return None;
        };
        let path = source.path().display().to_string();
        let name = source
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let name = if matches!(source, Source::Tab { dirty: true, .. }) {
            format!("• {name}  ·  Unsaved")
        } else {
            name.into_owned()
        };
        ui.add(Label::new(RichText::new(name).color(SECONDARY).size(11.5)).truncate())
            .on_hover_text(path);
        if !ui.available_rect_before_wrap().is_positive() {
            return None;
        }
        match &mut self.page {
            Page::Empty => {}
            Page::Waiting(_) | Page::Reading(_) => {
                ui.spinner();
            }
            Page::Ready(Ok(Content::Text(text))) => {
                ui.push_id(source.path(), |ui| text.show(ui));
            }
            Page::Ready(Ok(Content::Image(image))) => picture::show(ui, image),
            Page::Ready(Err(error)) => {
                ui.add(Label::new(error.as_str()).wrap());
            }
            Page::Pdf(pdf) => pdf.show(ui),
        }
        None
    }
}

fn read(file: &Selection) -> ResultPage {
    if tree::media(file.relative()) {
        file.read()
            .and_then(|bytes| picture::decode(&bytes))
            .map(Content::Image)
            .map_err(String::from)
    } else {
        file.read_text()
            .map(|s| Content::Text(text_view::Text::new(file.relative(), s)))
            .map_err(|e| e.to_string())
    }
}
