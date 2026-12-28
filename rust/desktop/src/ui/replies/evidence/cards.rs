use super::*;

fn kind(item: &Item) -> &'static str {
    match item.kind {
        Kind::Patch => match item.action {
            Some(Action::Add) => "Add",
            Some(Action::Update) => "Edit",
            Some(Action::Delete) => "Delete",
            None => "Patch",
        },
        Kind::Artifact => "Output",
        Kind::Cell => "Python",
        Kind::Check => "Command",
        Kind::Tool => "Tool",
    }
}

fn outcome(item: &Item) -> (&'static str, Color32) {
    match item.status {
        Status::UnknownEffect => ("Outcome unknown", AMBER),
        Status::Pending => ("Pending", AMBER),
        Status::Error => ("Failed", Color32::LIGHT_RED),
        Status::Cancelled => ("Cancelled", MUTED),
        Status::Ok if item.kind == Kind::Check => ("Recorded", SECONDARY),
        Status::Ok => ("Completed", SECONDARY),
    }
}

fn verification(item: &Item) -> (&'static str, Color32) {
    use Verification::*;
    let delete = item.action == Some(Action::Delete);
    match item.verification {
        Some(Earlier) if item.kind == Kind::Check => {
            ("Earlier project · File version unverified", AMBER)
        }
        Some(Earlier) => ("Earlier version", AMBER),
        _ if item.kind == Kind::Check => ("File version unverified", AMBER),
        Some(Current) if delete => ("Absent at read", GREEN),
        Some(Current) => ("Matched at read", GREEN),
        Some(Changed) if delete => ("Present again", AMBER),
        Some(Changed)
            if item.kind == Kind::Artifact
                && item.path.is_some()
                && item.artifact_ref.is_some() =>
        {
            ("Differs from verified export", AMBER)
        }
        Some(Changed) => ("Changed since run", AMBER),
        Some(Missing) => ("Missing", AMBER),
        Some(Unverified) | None => ("Unverified", AMBER),
    }
}

fn details(ui: &mut Ui, item: &Item, outdated: bool) {
    let (status, color) = outcome(item);
    ui.horizontal_wrapped(|ui| {
        ui.label(mono(status, color));
        if let Some(code) = item.exit_code {
            ui.label(mono(
                format!("Exit {code}"),
                if code == 0 {
                    SECONDARY
                } else {
                    Color32::LIGHT_RED
                },
            ));
        }
        if outdated {
            ui.label(mono("Stale pin", AMBER));
        }
        if item.kind != Kind::Tool || item.verification.is_some() {
            let (caption, color) = verification(item);
            ui.add(Label::new(mono(caption, if outdated { MUTED } else { color })).wrap());
        }
    });
    if let Some(path) = &item.path {
        ui.add(Label::new(mono(path, PAPER)).wrap().selectable(true));
    }
}

fn heading(ui: &mut Ui, item: &Item) {
    let title = match item.execution_count {
        Some(count) => format!("{} [{count}]", kind(item)),
        None => kind(item).to_owned(),
    };
    ui.label(mono(title, SECONDARY));
    if !item.label.eq_ignore_ascii_case(kind(item)) {
        ui.add(Label::new(RichText::new(&item.label).size(13.).strong().color(PAPER)).wrap());
    }
}

fn preview(ui: &mut Ui, text: &str) {
    ui.label(mono("Output preview", MUTED));
    Frame::NONE
        .fill(Color32::from_gray(14))
        .inner_margin(7)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(Label::new(mono(text, PAPER)).wrap().selectable(true));
        });
}

fn origin(ui: &mut Ui, item: &Item, show_output: bool) {
    if item.generation.is_none()
        && item.sequence.is_none()
        && item.artifact_ref.is_none()
        && (!show_output || item.result_preview.is_none())
    {
        return;
    }
    let id = ui.make_persistent_id("origin");
    let open = ui.data(|d| d.get_temp::<bool>(id).unwrap_or_default());
    let title = if open {
        "Hide record"
    } else if show_output && item.result_preview.is_some() {
        "Inspect output"
    } else {
        "Inspect source"
    };
    if toggle(ui, title, open) {
        ui.data_mut(|d| d.insert_temp(id, !open));
    }
    if open {
        if let (Some(sequence), Some(generation)) = (item.sequence, item.generation) {
            ui.add(
                Label::new(mono(
                    format!("Recent cells  /  Generation {generation}  ·  Cell {sequence}"),
                    SECONDARY,
                ))
                .wrap(),
            );
        }
        if show_output && let Some(text) = &item.result_preview {
            preview(ui, text);
        }
        if let Some(id) = &item.artifact_ref {
            ui.label(mono("Output reference", MUTED));
            ui.add(Label::new(mono(id, SECONDARY)).wrap().selectable(true));
        }
    }
}

pub(super) fn row(ui: &mut Ui, view: &Evidence, run: &str, item: &Item) -> Option<Intent> {
    let mut intent = None;
    ui.horizontal_wrapped(|ui| {
        heading(ui, item);
        let at = view
            .pins
            .iter()
            .position(|p| p.run == run && p.item.id == item.id);
        let enabled = at.is_some() || view.pins.len() < 2;
        let caption = if at.is_some() { "Unpin" } else { "Pin result" };
        if ui
            .add_enabled(enabled, Button::new(caption).small())
            .on_disabled_hover_text("Remove one of the two pins to compare a different result.")
            .on_hover_text(
                "Keep up to two snapshots below this conversation. Pins stay in this window only.",
            )
            .clicked()
        {
            intent = Some(match at {
                Some(index) => Intent::Remove(index),
                None => Intent::Pin {
                    run: run.into(),
                    id: item.id.clone(),
                },
            });
        }
    });
    details(ui, item, false);
    origin(ui, item, true);
    intent
}

fn card(ui: &mut Ui, pin: &Pin, index: usize, source: Option<Rect>) -> Option<Intent> {
    let mut action = None;
    Frame::NONE
        .fill(PANEL)
        .stroke((1., EDGE))
        .inner_margin(9)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(mono(if index == 0 { "A" } else { "B" }, GREEN));
                heading(ui, &pin.item);
                if let Some(source) = source
                    && ui.small_button("Go to answer").clicked()
                {
                    ui.scroll_to_rect(source, Some(Align::Center));
                }
                if ui.small_button("Remove pin").clicked() {
                    action = Some(Intent::Remove(index));
                }
            });
            details(ui, &pin.item, pin.outdated);
            if let Some(text) = &pin.item.result_preview {
                preview(ui, text);
            }
            origin(ui, &pin.item, false);
        });
    action
}

pub(super) fn comparison(
    ui: &mut Ui,
    pins: &[Pin],
    sources: [Option<Rect>; 2],
    jump: bool,
) -> Option<Intent> {
    let mut action = None;
    let pair = pins.len() == 2;
    let key = ui.make_persistent_id(("fold", pins.len()));
    if jump {
        ui.data_mut(|d| d.insert_temp(key, false));
    }
    let folded = ui.data(|d| d.get_temp::<bool>(key).unwrap_or_default());
    ui.separator();
    let title_bar = ui
        .horizontal_wrapped(|ui| {
            let title = if pair {
                "Compare results"
            } else {
                "Pinned result"
            };
            if toggle(ui, if folded { title } else { "Hide pins" }, !folded) {
                ui.data_mut(|d| d.insert_temp(key, !folded));
            }
            ui.label(mono(
                if pair {
                    "A / B   ·   Pinned snapshots"
                } else {
                    "1 / 2   ·   Pin another result to compare"
                },
                SECONDARY,
            ));
        })
        .response;
    if jump {
        ui.scroll_to_rect(title_bar.rect, Some(Align::Min));
    }
    if folded {
        return None;
    }
    let mut draw = |ui: &mut Ui, index: usize| {
        let pin = &pins[index];
        ui.push_id((&pin.run, &pin.item.id), |ui| {
            if let Some(result) = card(ui, pin, index, sources[index]) {
                action = Some(result);
            }
        });
    };
    if pair && ui.available_width() >= 520. {
        ui.columns(2, |columns| {
            draw(&mut columns[0], 0);
            draw(&mut columns[1], 1);
        });
    } else {
        for i in 0..pins.len() {
            draw(ui, i);
        }
    }
    ui.weak("Snapshots from this chat. Refresh a run to check for later changes.");
    action
}
