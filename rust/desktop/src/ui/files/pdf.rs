// Pages only. The PDF never reaches a web view or leaves the validated file reader.
use super::*;
use crate::workbench::Selection;

#[cfg(target_os = "macos")]
mod quartz;

#[cfg(not(target_os = "macos"))]
pub(super) struct Preview;
#[cfg(not(target_os = "macos"))]
impl Preview {
    pub(super) fn new(_: Selection, _: Context) -> Self {
        Self
    }
    pub(super) fn show(&mut self, ui: &mut Ui) {
        ui.weak("Local PDF rendering isn’t available on this platform.");
    }
}

#[cfg(target_os = "macos")]
pub(super) use reader::Preview;

#[cfg(target_os = "macos")]
mod reader {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    };

    pub(in crate::ui::files) struct Preview {
        request: SyncSender<usize>,
        result: Receiver<Result<quartz::Page, &'static str>>,
        cancelled: Arc<AtomicBool>,
        texture: Option<TextureHandle>,
        error: Option<&'static str>,
        page: usize,
        pages: usize,
        zoom: f32,
    }

    impl Drop for Preview {
        fn drop(&mut self) {
            self.cancelled.store(true, Ordering::Release);
        }
    }

    impl Preview {
        pub(in crate::ui::files) fn new(selected: Selection, ctx: Context) -> Self {
            let (request, rx) = mpsc::sync_channel(1);
            let (tx, result) = mpsc::sync_channel(1);
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop = cancelled.clone();
            // One retained document per open preview. Closing drops the channel
            // and the worker releases its handles after any current page.
            let _ = std::thread::Builder::new()
                .name("pdf-pages".into())
                .spawn(move || {
                    let data = selected.read();
                    let document = data
                        .as_deref()
                        .map_err(|e| *e)
                        .and_then(quartz::Document::open);
                    while let Ok(index) = rx.recv() {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let value = document
                            .as_ref()
                            .map_err(|e| *e)
                            .and_then(|pdf| pdf.render(index));
                        let failed = value.is_err();
                        if stop.load(Ordering::Acquire) || tx.send(value).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                        if failed {
                            break;
                        }
                    }
                });
            let _ = request.try_send(1);
            Self {
                request,
                result,
                cancelled,
                texture: None,
                error: None,
                page: 1,
                pages: 0,
                zoom: 1.,
            }
        }
        pub(in crate::ui::files) fn show(&mut self, ui: &mut Ui) {
            if self.texture.is_none() && self.error.is_none() {
                match self.result.try_recv() {
                    Ok(Ok(page)) => {
                        self.pages = page.pages;
                        self.texture = Some(ui.ctx().load_texture(
                            "project-pdf",
                            page.image,
                            TextureOptions::LINEAR,
                        ));
                    }
                    Ok(Err(e)) => self.error = Some(e),
                    Err(TryRecvError::Disconnected) => {
                        self.error = Some("Could not render this PDF.")
                    }
                    Err(TryRecvError::Empty) => {
                        ui.spinner();
                        return;
                    }
                }
            }
            if let Some(e) = self.error {
                ui.weak(e);
                return;
            }
            let mut next = self.page;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(self.page > 1, Button::new("‹"))
                    .on_hover_text("Previous page")
                    .clicked()
                {
                    next -= 1;
                }
                ui.label(format!("{} / {}", self.page, self.pages));
                if ui
                    .add_enabled(self.page < self.pages, Button::new("›"))
                    .on_hover_text("Next page")
                    .clicked()
                {
                    next += 1;
                }
                if ui.small_button("−").on_hover_text("Zoom out").clicked() {
                    self.zoom = (self.zoom / 1.25).max(0.5);
                }
                if ui.small_button("Fit").clicked() {
                    self.zoom = 1.;
                }
                if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                    self.zoom = (self.zoom * 1.25).min(8.);
                }
            });
            if next != self.page {
                self.texture = None;
                self.page = next;
                if self.request.try_send(next).is_err() {
                    self.error = Some("Close the preview and try again.");
                }
                ui.ctx().request_repaint();
                return;
            }
            if let Some(texture) = &self.texture {
                let frame = ui.available_size();
                if frame.x <= 1. || frame.y <= 1. {
                    return;
                }
                let size = texture.resolution_vec2();
                let target = size * ((frame.x / size.x).min(frame.y / size.y) * self.zoom);
                ScrollArea::both()
                    .id_salt(("pdf", texture.id()))
                    .auto_shrink([false, false])
                    .show_viewport(ui, |ui, viewport| {
                        let bounds = ui.allocate_space(target.max(viewport.size())).1;
                        ui.painter().image(
                            texture.id(),
                            Rect::from_center_size(bounds.center(), target),
                            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                            Color32::WHITE,
                        );
                    });
            }
        }
    }
}
