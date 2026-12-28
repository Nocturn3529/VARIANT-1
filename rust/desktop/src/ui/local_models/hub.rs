use super::*;
use crate::local_models::hub::{ORIGIN, Operation, Page, Panel};

fn button(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    id: &str,
    label: &str,
    enabled: bool,
) -> bool {
    let b = ui.add_enabled(enabled, Button::new(label));
    manager.watch(id, &b);
    b.clicked()
}

pub(super) fn tabs(ui: &mut Ui, panel: &mut Panel, manager: &mut sidebar::Manager) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.;
        let narrow = ui.available_width() < 300.;
        for (page, label, width) in [
            (Page::Installed, "Installed", if narrow { 72. } else { 92. }),
            (Page::Search, "Find models", if narrow { 94. } else { 108. }),
            (
                Page::Downloads,
                "Downloads",
                if narrow { 92. } else { 106. },
            ),
        ] {
            let chosen = page == panel.page || page == Page::Search && panel.page == Page::Files;
            let tab = forms::segment(ui, label, width, chosen);
            manager.watch(label, &tab);
            if tab.clicked() && panel.page != page {
                panel.navigate(page);
            }
        }
    });
    ui.add_space(4.);
}

fn credential(ui: &mut Ui, panel: &mut Panel, manager: &mut sidebar::Manager) {
    if panel.key_available() {
        let key = ui.checkbox(
            &mut panel.use_key,
            "Use the saved Hugging Face key for the next action only",
        );
        manager.watch("Hub key", &key);
    } else {
        ui.weak("Using anonymous access.");
    }
}

fn field(ui: &mut Ui, name: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.weak(name);
        entry(ui, value);
    });
}

fn search(ui: &mut Ui, panel: &mut Panel, manager: &mut sidebar::Manager) -> Option<Operation> {
    forms::section(ui, "Hugging Face");
    ui.label("Find GGUF models on Hugging Face");
    ui.weak("Review each request before it goes to huggingface.co.");
    let field = ui.add(
        TextEdit::singleline(&mut panel.query)
            .hint_text("Model name or publisher")
            .char_limit(200)
            .desired_width(f32::INFINITY),
    );
    manager.watch("Hub query", &field);
    if field.changed() {
        panel.results = None;
    }
    credential(ui, panel, manager);
    if button(ui, manager, "Hub search", "Search…", panel.searchable()) {
        return Some(Operation::Search);
    }
    let rows = panel.results.as_ref()?;
    if rows.is_empty() {
        ui.weak("No repositories matched this search.");
    }
    for (index, row) in rows.iter().enumerate() {
        ui.separator();
        let inspect = rows::split(
            ui,
            108.,
            |ui| {
                entry(ui, &row.repo);
                rows::meta(ui, format!("{} downloads", row.downloads));
                if row.gated {
                    ui.label("Access approval required");
                }
            },
            |ui| {
                button(
                    ui,
                    manager,
                    &format!("Hub files {index}"),
                    "List files…",
                    true,
                )
            },
        );
        if inspect {
            return Some(Operation::Files(index));
        }
    }
    None
}

fn files(ui: &mut Ui, panel: &mut Panel, manager: &mut sidebar::Manager) -> Option<Operation> {
    let catalog = panel.catalog.as_ref()?;
    rows::inset(ui, |ui| {
        rows::value(ui, "Repository", &catalog.repo);
        rows::value(ui, "Commit", &catalog.revision);
    });
    ui.weak(
        "Choose one model and an optional vision projector. Split files are included together.",
    );
    credential(ui, panel, manager);
    let c = panel.catalog.as_mut()?;
    if c.variants.is_empty() {
        ui.label("No GGUF files in this repository.");
    }
    for projector in [false, true] {
        let mut heading = false;
        for (index, variant) in c
            .variants
            .iter()
            .enumerate()
            .filter(|(_, v)| v.projector == projector)
        {
            if !heading {
                ui.separator();
                ui.strong(if projector {
                    "Vision projector"
                } else {
                    "Model"
                });
                heading = true;
            }
            let active = if projector {
                &mut c.projector
            } else {
                &mut c.model
            };
            let mut selected = *active == Some(index);
            let name = if variant.complete {
                format!("{} · {}", variant.label, size(variant.bytes))
            } else {
                format!("{} · Incomplete", variant.label)
            };
            let option = ui
                .add_enabled_ui(variant.complete, |ui| {
                    if projector {
                        ui.checkbox(&mut selected, name)
                    } else {
                        ui.radio(selected, name)
                    }
                })
                .inner;
            manager.watch(&format!("Hub variant {index}"), &option);
            if option.clicked() {
                *active = if projector && !selected {
                    None
                } else {
                    Some(index)
                };
            }
        }
    }
    ui.separator();
    let selection = c.selected();
    if let Some(s) = &selection {
        let count = s.files.len();
        ui.label(format!(
            "{} total · {count} {}",
            size(s.bytes),
            if count == 1 { "file" } else { "files" }
        ));
    }
    button(
        ui,
        manager,
        "Hub download",
        "Review download…",
        selection.is_some(),
    )
    .then_some(Operation::Download)
}

fn downloads(ui: &mut Ui, panel: &Panel, manager: &mut sidebar::Manager) -> Option<Operation> {
    forms::section(ui, "Download history");
    if panel.jobs.is_empty() {
        ui.weak("No downloads recorded for this profile.");
    }
    for (index, job) in panel.jobs.iter().enumerate() {
        ui.separator();
        entry(ui, &job.repo);
        let status = match job.status.as_str() {
            "running" => "Downloading",
            "done" => "Downloaded",
            "cancelled" => "Cancelled",
            "interrupted" => "Interrupted",
            _ => "Failed",
        };
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(status);
            rows::meta(
                ui,
                format!("{} of {}", size(job.done_bytes), size(job.total_bytes)),
            );
            if job.status == "running" {
                cancel = button(
                    ui,
                    manager,
                    &format!("Hub cancel {index}"),
                    "Cancel download…",
                    true,
                );
            }
        });
        if job.status == "running" && job.total_bytes > 0 {
            ui.add(
                ProgressBar::new((job.done_bytes as f32 / job.total_bytes as f32).min(1.))
                    .fill(GREEN)
                    .desired_height(4.)
                    .corner_radius(0.),
            );
        }
        if cancel {
            return Some(Operation::Cancel(index));
        }
        ui.push_id(&job.id, |ui| {
            ui.collapsing("File details", |ui| {
                entry(ui, &job.id);
                entry(ui, &job.revision);
                for path in &job.paths {
                    entry(ui, path);
                }
            })
        });
    }
    None
}

fn review(ui: &mut Ui, panel: &Panel, manager: &mut sidebar::Manager) -> Option<bool> {
    let (kind, action) = panel.reviewing()?;
    let label = match kind {
        Operation::Search => "Search",
        Operation::Files(_) => "List files",
        Operation::Download => "Download",
        Operation::Cancel(_) => "Cancel download",
        Operation::Remove(_) => "Delete files",
    };
    ui.strong(match kind {
        Operation::Search => "Review search",
        Operation::Files(_) => "Review file listing",
        Operation::Download => "Review download",
        Operation::Cancel(_) => "Review cancellation",
        Operation::Remove(_) => "Remove downloaded model",
    });
    if !matches!(kind, Operation::Cancel(_) | Operation::Remove(_)) {
        entry(ui, ORIGIN);
        if action["credential"] == "saved" {
            ui.label("Send the saved Hugging Face key to this origin for this action only.");
        } else {
            ui.label("This request uses anonymous access.");
        }
    }
    ui.separator();
    match kind {
        Operation::Remove(index) => {
            let (dir, manifest) = panel.removal(index)?;
            let source = &action["source"];
            ui.label("This permanently deletes the listed files and their download record from this profile.");
            entry(ui, source["repo"].as_str()?);
            field(ui, "Commit", source["revision"].as_str()?);
            field(ui, "Model ID", action["model_id"].as_str()?);
            field(ui, "File identity", action["file_identity"].as_str()?);
            ui.weak("Folder");
            entry(ui, dir);
            ui.separator();
            for file in &manifest.files {
                entry(ui, &file.path);
                ui.weak(format!(
                    "{} · {} bytes",
                    if file.projector {
                        "Vision projector"
                    } else {
                        "Model"
                    },
                    file.bytes
                ));
            }
            entry(ui, &manifest.metadata_file);
            ui.weak(format!(
                "Download record · {} bytes",
                manifest.metadata_bytes
            ));
            ui.strong(format!(
                "{} total · {} files",
                size(manifest.total_bytes + manifest.metadata_bytes),
                manifest.files.len() + 1
            ));
        }
        Operation::Search => {
            ui.label("Search for GGUF repositories with this query.");
            entry(ui, action["query"].as_str()?);
        }
        Operation::Files(_) => {
            ui.label("Read the file list and current commit on the main branch.");
            entry(ui, action["repo"].as_str()?);
        }
        Operation::Download => {
            let catalog = panel.catalog.as_ref()?;
            let selection = catalog.selected()?;
            entry(ui, &catalog.repo);
            field(ui, "Commit", &catalog.revision);
            ui.label(format!(
                "Save {} ({} bytes) in this profile. The model will stay unloaded.",
                size(selection.bytes),
                selection.bytes
            ));
            ui.weak("Hugging Face may redirect files to its download servers. Redirects receive no saved key.");
            for file in selection.files {
                ui.separator();
                entry(ui, &file.path);
                ui.weak(format!(
                    "{} · {} bytes",
                    if file.projector {
                        "Vision projector"
                    } else {
                        "Model"
                    },
                    file.bytes
                ));
                if file.sha256.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, "No SHA-256 provided for this file.");
                } else {
                    field(ui, "SHA-256", &file.sha256);
                }
            }
        }
        Operation::Cancel(index) => {
            let job = panel.jobs.get(index)?;
            ui.label("Stop this transfer if it is still running. Installed models stay on disk.");
            entry(ui, &job.repo);
            field(ui, "Commit", &job.revision);
            field(ui, "Transfer", &job.id);
            for path in &job.paths {
                entry(ui, path);
            }
        }
    }
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if button(ui, manager, "Hub back", "Back", true) {
            Some(false)
        } else if button(ui, manager, "Hub approve", label, true) {
            Some(true)
        } else {
            None
        }
    })
    .inner
}

pub(super) fn draw(
    ui: &mut Ui,
    lib: &mut Library,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    let panel = lib.hub.as_mut()?;
    if let Some(note) = panel.notice {
        ui.label(note);
    }
    if panel.busy() {
        ui.weak("Waiting for the host…");
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        return None;
    }
    if panel.reviewing().is_some() {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let approved = review(ui, panel, manager)?;
        return panel.decide(approved, now);
    }
    if (panel.blocked || panel.page == Page::Downloads)
        && button(ui, manager, "Refresh downloads", "Refresh", true)
    {
        lib.downloads = panel.page == Page::Downloads;
        return lib.refresh(now);
    }
    if panel.blocked {
        return None;
    }
    let op = match panel.page {
        Page::Installed => None,
        Page::Search => search(ui, panel, manager),
        Page::Files => {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            files(ui, panel, manager)
        }
        Page::Downloads => downloads(ui, panel, manager),
    }?;
    panel.propose(op, now)
}
