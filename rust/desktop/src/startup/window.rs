use super::Guidance;
use crate::art::{GREEN, INK};
use eframe::egui::{self, Button, Frame, Key, Margin, RichText, Ui, ViewportCommand, vec2};

pub(super) fn show(message: Guidance) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VARIANT-1 · Startup")
            .with_app_id("variant1.startup")
            .with_inner_size([460., 235.])
            .with_min_inner_size([320., 235.]),
        persist_window: false,
        run_and_return: true,
        ..Default::default()
    };
    eframe::run_native(
        "VARIANT-1 · Startup",
        options,
        Box::new(move |cc| {
            crate::ui::desktop_style(&cc.egui_ctx);
            Ok(Box::new(message))
        }),
    )
}

impl Guidance {
    pub(super) fn contents(self, ui: &mut Ui) {
        Frame::new()
            .fill(INK)
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.label(RichText::new("VARIANT-1").strong().color(GREEN));
                ui.add_space(4.);
                ui.label(RichText::new(self.title).size(18.).strong());
                ui.label(self.detail);
                ui.add_space(10.);
                let close = Button::new(RichText::new("Close").strong().color(INK)).fill(GREEN);
                if ui.add_sized(vec2(84., 30.), close).clicked()
                    || ui.input(|i| i.key_pressed(Key::Escape))
                {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            });
    }
}

impl eframe::App for Guidance {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.contents(ui);
    }
}
