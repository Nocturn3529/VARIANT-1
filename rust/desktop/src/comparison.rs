use crate::art::{EDGE, GREEN, INK, MUTED, PANEL, PAPER};
use crate::host::compare::{self, Report, Source};
#[cfg(any(target_os = "linux", windows, test))]
use crate::ui::directory::{Browser, Decision};
use eframe::egui::{
    self, Button, Context, Frame, Key, Margin, Modifiers, Response, RichText, ScrollArea, TextEdit,
    Ui, ViewportCommand, vec2,
};
use state::{Check, Operation, Selection, sources};
use std::{ffi::OsString, io, time::Duration};

#[cfg(feature = "smoke")]
mod smoke;
mod state;
#[cfg(test)]
mod tests;

pub(crate) fn requested(args: impl Iterator<Item = OsString>) -> io::Result<bool> {
    let args = args.collect::<Vec<_>>();
    if matches!(args.as_slice(), [arg] if arg == "--compare-profiles") {
        return Ok(true);
    }
    if args.iter().any(|a| {
        a == "--compare-profiles" || a.to_string_lossy().starts_with("--compare-profiles=")
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use --compare-profiles on its own.",
        ));
    }
    Ok(false)
}

pub(crate) fn open() -> eframe::Result<()> {
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/branding/icon-mac.png"))
            .expect("bundled application icon");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VARIANT-1 · Compare profiles")
            .with_app_id("variant1.profile-comparison")
            .with_icon(icon)
            .with_inner_size([720., 680.])
            .with_min_inner_size([440., 360.]),
        ..Default::default()
    };
    eframe::run_native(
        "VARIANT-1 · Compare profiles",
        options,
        Box::new(|cc| {
            crate::ui::desktop_style(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            ctrlc::set_handler(move || ctx.send_viewport_cmd(ViewportCommand::Close))?;
            #[cfg(feature = "smoke")]
            let app = Comparison {
                driver: smoke::Driver::load(),
                ..Default::default()
            };
            #[cfg(not(feature = "smoke"))]
            let app = Comparison::default();
            Ok(Box::new(app))
        }),
    )
}

#[derive(Default)]
struct Comparison {
    selection: Selection,
    check: Check,
    closing: bool,
    #[cfg(feature = "smoke")]
    driver: Option<smoke::Driver>,
    #[cfg(target_os = "macos")]
    picker: Option<(Field, std::sync::mpsc::Receiver<Option<String>>)>,
    #[cfg(any(target_os = "linux", windows, test))]
    directory: Option<(Field, Selection, Browser)>,
}

#[derive(Clone, Copy, Debug, Hash)]
enum Field {
    Original,
    Trial,
}

impl Comparison {
    fn choosing(&self) -> bool {
        #[cfg(all(target_os = "macos", test))]
        if self.picker.is_some() {
            return true;
        }
        #[cfg(any(target_os = "linux", windows, test))]
        return self.directory.is_some();
        #[cfg(all(target_os = "macos", not(test)))]
        return self.picker.is_some();
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows, test)))]
        false
    }

    fn value(&mut self, field: Field) -> &mut String {
        match field {
            Field::Original => &mut self.selection.original,
            Field::Trial => &mut self.selection.trial,
        }
    }

    #[cfg(any(target_os = "linux", windows, test))]
    fn browse(&mut self, field: Field) {
        let picker = Browser::new(self.value(field));
        self.directory = Some((field, self.selection.clone(), picker));
    }

    #[cfg(any(target_os = "linux", windows, test))]
    fn directory_dialog(&mut self, ctx: &Context) {
        let Some((field, target, mut browser)) = self.directory.take() else {
            return;
        };
        if self.closing || self.check.running() || target != self.selection {
            return;
        }
        let title = match field {
            Field::Original => "Choose the original profile",
            Field::Trial => "Choose the trial copy",
        };
        match browser.show(ctx, title, true) {
            Decision::Pending => self.directory = Some((field, target, browser)),
            Decision::Cancel => ctx.request_repaint(),
            Decision::Selected(path) => {
                *self.value(field) = path;
                self.check.result = None;
                ctx.request_repaint();
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn poll_picker(&mut self) {
        use std::sync::mpsc::TryRecvError;
        if let Some((field, rx)) = self.picker.take() {
            match rx.try_recv() {
                Ok(Some(path)) => {
                    *self.value(field) = path;
                    self.check.result = None;
                }
                Err(TryRecvError::Empty) => self.picker = Some((field, rx)),
                _ => (),
            }
        }
    }

    fn observe(&mut self, ctx: &Context) {
        #[cfg(target_os = "macos")]
        self.poll_picker();
        let close = ctx.input(|i| i.viewport().close_requested());
        if close || ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Q)) {
            self.closing = true;
        }
        if self.closing {
            self.check.cancel();
        }
        if close && self.check.running() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.request_repaint();
            return;
        }
        self.check.poll();
        if self.check.running() {
            ctx.request_repaint_after(Duration::from_millis(60));
        } else if self.closing && !close {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn path_field(&mut self, ui: &mut Ui, field: Field) {
        let label = ui.strong(match field {
            Field::Original => "Original profile folder",
            Field::Trial => "Trial copy folder",
        });
        ui.horizontal(|ui| {
            let width = ui.available_width()
                - if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
                    96.
                } else {
                    0.
                };
            let edit = ui.add(
                TextEdit::singleline(self.value(field))
                    .id(egui::Id::unique(field))
                    .desired_width(width.max(100.))
                    .hint_text("Full local path"),
            );
            if edit.labelled_by(label.id).changed() {
                self.check.result = None;
            }
            #[cfg(any(target_os = "linux", windows))]
            if ui.button("Choose…").clicked() && !self.choosing() {
                self.browse(field);
            }
            #[cfg(target_os = "macos")]
            if ui.button("Choose…").clicked() && !self.choosing() {
                use crate::ui::folder;
                self.picker = Some((
                    field,
                    folder::open(ui.ctx().clone(), folder::Purpose::Profile),
                ));
            }
        });
    }

    fn form(&mut self, ui: &mut Ui, run: Operation) -> Response {
        ui.add_enabled_ui(
            !self.check.running() && !self.choosing() && !self.closing,
            |ui| {
                ui.strong("Original profile");
                ui.horizontal_wrapped(|ui| {
                    for &(source, name) in sources() {
                        let choice = ui.radio(self.selection.source == Some(source), name);
                        #[cfg(feature = "smoke")]
                        if source == Source::Standalone
                            && let Some(driver) = &mut self.driver
                        {
                            driver.standalone = Some(choice.rect.center());
                        }
                        if choice.clicked() && self.selection.source != Some(source) {
                            self.selection.change_source(source);
                            self.check.result = None;
                        }
                    }
                });
                ui.add_space(4.);
                if self.selection.source == Some(Source::Development) {
                    ui.label("The source checkout supplies the original profile.");
                } else {
                    self.path_field(ui, Field::Original);
                }
                ui.add_space(4.);
                self.path_field(ui, Field::Trial);
            },
        );
        ui.add_space(6.);
        let validation = self.selection.request().err();
        let active = self.check.running();
        let response = ui
            .horizontal_wrapped(|ui| {
                let button = ui.add_enabled(
                    validation.is_none() && !active && !self.choosing() && !self.closing,
                    Button::new(RichText::new("Compare").strong().color(INK))
                        .fill(GREEN)
                        .min_size(vec2(100., 28.)),
                );
                if active {
                    if self.check.stopping() {
                        ui.label("Stopping comparison…");
                    } else {
                        if ui.button("Cancel").clicked() {
                            self.check.cancel();
                        }
                        ui.label("Checking both profiles…");
                    }
                } else if let Some(message) = validation {
                    ui.weak(message);
                }
                button
            })
            .inner;
        if response.clicked() && !self.choosing() {
            self.check.begin(&self.selection, run);
        }
        #[cfg(feature = "smoke")]
        if let Some(driver) = &mut self.driver {
            driver.tick(&response, &self.selection, &self.check);
        }
        response
    }

    fn draw(&mut self, ui: &mut Ui, run: Operation) {
        ui.heading("Compare profiles");
        ui.label("Quit both apps and stop their hosts first. This check compares saved records and tests upgrades on temporary copies.");
        ui.weak("Both profiles stay closed and separate. No records are imported or merged.");
        ui.add_space(6.);
        ui.separator();
        ui.add_space(4.);
        self.form(ui, run);
        #[cfg(any(target_os = "linux", windows, test))]
        self.directory_dialog(ui.ctx());
        if let Some(result) = &self.check.result {
            ui.add_space(8.);
            ui.separator();
            match result {
                Ok(report) => summary(ui, report),
                Err(failure) => {
                    ui.strong("Comparison unavailable");
                    ui.label(failure.message);
                }
            }
        }
    }
}

impl eframe::App for Comparison {
    #[cfg(feature = "smoke")]
    fn raw_input_hook(&mut self, _ctx: &Context, input: &mut egui::RawInput) {
        if let Some(driver) = &mut self.driver {
            input.events.append(&mut driver.events);
        }
    }

    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.observe(ctx);
        #[cfg(feature = "smoke")]
        if !self.closing
            && let Some(driver) = &mut self.driver
        {
            driver.paint.poll(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new().inner_margin(Margin::same(20)).show(ui, |ui| {
                    self.draw(ui, compare::run);
                });
            });
    }
}

fn summary(ui: &mut Ui, report: &Report) {
    ui.strong("Saved records at the last check");
    ui.label(format!(
        "Existing branches extended in the trial  {}",
        report.extended_branches
    ));
    let narrow = ui.available_width() < 550.;
    Frame::new()
        .fill(PANEL)
        .stroke((1., EDGE))
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, row) in report.rows.iter().enumerate() {
                if i != 0 {
                    ui.separator();
                }
                let kept = row
                    .retained
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".to_string());
                if narrow {
                    ui.label(row.label);
                }
                ui.horizontal_wrapped(|ui| {
                    if !narrow {
                        ui.add_sized(
                            [ui.available_width() * 0.39, 18.],
                            egui::Label::new(row.label).wrap(),
                        );
                    }
                    ui.label(RichText::new(format!("Retained  {kept}")).color(PAPER));
                    ui.add_space(10.);
                    ui.label(RichText::new(format!("Extra in trial  {}", row.added)).color(PAPER));
                });
            }
        });
    ui.label(RichText::new("A dash means the original had no such receipt table. Extra records do not tell you when they were created or whether an action was delivered.").color(MUTED));
    for (heading, findings) in [
        ("Original profile", &report.original),
        ("Trial copy", &report.trial),
    ] {
        ui.add_space(4.);
        ui.strong(heading);
        if findings.is_empty() {
            ui.weak("No warnings reported.");
        } else {
            for finding in findings {
                ui.label(*finding);
            }
        }
    }
    ui.add_space(4.);
    ui.label("Keep both profiles. Check delivery at its destination before trying again.");
}
