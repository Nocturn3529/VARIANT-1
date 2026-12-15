use super::Report;
use crate::art::{EDGE, MUTED, PANEL, PAPER};
use crate::host::compare::{Artifacts, Files, Jobs, Row};
use eframe::egui::{self, Frame, RichText, Ui};

fn records(ui: &mut Ui, rows: &[Row]) {
    let narrow = ui.available_width() < 550.;
    Frame::new()
        .fill(PANEL)
        .stroke((1., EDGE))
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, row) in rows.iter().enumerate() {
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
}

fn files(ui: &mut Ui, label: &str, files: Option<Files>) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(label);
        if let Some(Files { objects, bytes }) = files {
            let unit = if objects == 1 { "file" } else { "files" };
            let size = if bytes == 1 { "byte" } else { "bytes" };
            ui.label(format!("{objects} unique {unit} · {bytes} {size}"));
        } else {
            ui.weak("No file index recorded.");
        }
    });
}

fn artifacts(ui: &mut Ui, checked: &Artifacts) {
    ui.add_space(8.);
    ui.strong("Saved file contents");
    ui.label("File sizes and hashes are checked against the indexes after a simulated upgrade.");
    files(ui, "Original profile", checked.original);
    files(ui, "Trial copy", checked.trial);
    if checked.rows.is_empty() {
        ui.weak("The original has no file index to compare with the trial.");
    } else {
        ui.add_space(4.);
        ui.strong("File and access records before upgrade");
        records(ui, &checked.rows);
    }
}

fn jobs(ui: &mut Ui, heading: &str, groups: &[Jobs]) {
    ui.add_space(6.);
    ui.strong(heading);
    if groups.is_empty() {
        ui.weak("No job counts reported. Other work may still be queued.");
        return;
    }
    Frame::new()
        .fill(PANEL)
        .stroke((1., EDGE))
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, group) in groups.iter().enumerate() {
                if i != 0 {
                    ui.separator();
                }
                ui.label(group.label);
                ui.horizontal_wrapped(|ui| {
                    for (name, count) in [
                        ("First attempt", group.queued),
                        ("Continuation", group.continuation),
                        ("Retry", group.retry),
                        ("Held", group.held),
                    ] {
                        ui.label(RichText::new(format!("{name}  {count}")).color(PAPER));
                    }
                });
            }
        });
}

fn ownership(ui: &mut Ui, report: &Report) {
    ui.add_space(6.);
    if report.original_jobs.is_empty() && report.trial_jobs.is_empty() {
        ui.weak("Neither profile reported jobs for review. Other work may still be queued.");
        return;
    }
    ui.strong("Jobs to review");
    ui.label("These counts simulate recovery and can include work scheduled for later. Each job appears once per profile.");
    ui.weak("A continuation keeps the current attempt. A retry starts another attempt. Held jobs include paused, busy or blocked work.");
    jobs(ui, "Original profile jobs", &report.original_jobs);
    jobs(ui, "Trial copy jobs", &report.trial_jobs);
    ui.weak("The comparison runs no jobs and cannot confirm readiness or delivery.");
}

pub(super) fn show(ui: &mut Ui, report: &Report) {
    ui.strong("Saved records at the last check");
    ui.label(format!(
        "Existing branches extended in the trial  {}",
        report.extended_branches
    ));
    records(ui, &report.rows);
    ui.label(RichText::new("A dash means the original had no such receipt table. Extra records do not tell you when they were created or whether an action was delivered.").color(MUTED));
    if let Some(checked) = &report.artifacts {
        artifacts(ui, checked);
    } else {
        ui.weak("File contents were not checked.");
    }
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
    ownership(ui, report);
    ui.add_space(4.);
    ui.label("Keep both profiles. Check delivery at its destination before trying again.");
}
