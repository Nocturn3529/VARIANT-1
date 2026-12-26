use super::*;
use crate::accounts::access::{Access, Key, Mode, Scopes, Source};

fn state(ui: &mut Ui, enabled: bool) {
    if enabled {
        ui.colored_label(GREEN, "On");
    } else {
        ui.weak("Off");
    }
}

fn comparison(ui: &mut Ui, status: &Access, proposed: Option<Scopes>) {
    let next = proposed.unwrap_or(status.saved);
    model_rows::inset(ui, |ui| {
        let gap = if ui.available_width() > 400. {
            40.
        } else {
            12.
        };
        Grid::new("credential scopes")
            .num_columns(3)
            .spacing([gap, 8.])
            .show(ui, |ui| {
                ui.label(forms::caption("Credentials"));
                ui.label(forms::caption("Now"));
                ui.label(forms::caption(if proposed.is_some() {
                    "Proposed"
                } else {
                    "Saved"
                }));
                ui.end_row();
                for (name, current, future) in [
                    ("Models", status.current.models, next.models),
                    ("Services", status.current.services, next.services),
                ] {
                    ui.label(name);
                    state(ui, current);
                    state(ui, future);
                    ui.end_row();
                }
            });
    });
}

fn options(ui: &mut Ui, manager: &mut sidebar::Manager, status: &Access, next: &mut Scopes) {
    if status.source == Source::Environment {
        ui.label("Launch settings control access this time. To edit this profile, reopen VARIANT-1 without credential overrides.");
        return;
    }
    if status.restart_required {
        ui.colored_label(
            PAPER,
            "Quit and reopen VARIANT-1 to apply the saved choices.",
        );
    }
    if status.review_required || status.key_state == Key::Blocked {
        if status.can_disable() {
            ui.label("Saved access is off. Copying a profile or changing its key can invalidate the previous choice.");
            ui.label("Check the original key and profile permissions. Reset the saved choice here, then review access again.");
        } else {
            ui.label("Saved access is off. Check the profile permissions and original key, then refresh access.");
        }
        return;
    }
    if !status.can_grant() {
        ui.label("This profile can’t enable additional access.");
        return;
    }
    forms::section(ui, "Allow access after relaunch");
    let models = model_rows::toggle(ui, "Model providers", &mut next.models);
    manager.watch("Model providers", &models);
    let services = model_rows::toggle(ui, "Connected services", &mut next.services);
    manager.watch("Connected services", &services);
    ui.weak(if status.key_state == Key::Absent {
        "Enabling access will create a key in this profile."
    } else {
        "VARIANT-1 will use this profile’s existing key."
    });
}

pub(super) fn actions(
    ui: &mut Ui,
    panel: &mut Accounts,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    forms::section(ui, "Credential access");
    match &mut panel.stage {
        Stage::ReadingAccess { .. } => {
            ui.weak("Checking this profile…");
            return None;
        }
        Stage::SavingAccess { .. } => {
            ui.weak("Saving your choices…");
            return None;
        }
        Stage::EditAccess(edit) => {
            comparison(ui, &edit.status, None);
            ui.add_space(8.);
            ui.separator();
            options(ui, manager, &edit.status, &mut edit.next);
            if !edit.status.can_grant() && edit.status.can_disable() {
                edit.next = Scopes::default();
            }
            ui.add_space(8.);
            let allow = edit.status.can_grant() || edit.status.can_disable();
            let label = if !edit.status.can_grant() {
                "Review reset…"
            } else {
                "Review changes…"
            };
            if allow && button(ui, manager, label, edit.mode().is_some()) {
                panel.review_access(now);
                return None;
            }
        }
        Stage::ReviewAccess { edit, .. } => {
            let (effect, confirm) = match edit.mode()? {
                Mode::Create => (
                    "Create a key in this profile for the selected credentials.",
                    "Create key and save",
                ),
                Mode::UseExisting => (
                    "Use the existing key in this profile for the selected credentials.",
                    "Save access",
                ),
                Mode::Disable if edit.status.review_required => (
                    "Clear the previous access choice for this profile. Both groups will stay off after relaunch. The key and saved credentials are unchanged. Enabling access requires a separate review.",
                    "Reset saved access",
                ),
                Mode::Disable => (
                    "Turn off access for both groups. The key and stored credentials will stay in this profile.",
                    "Disable access",
                ),
            };
            comparison(ui, &edit.status, Some(edit.next));
            ui.add_space(10.);
            ui.label(effect);
            ui.weak(
                "VARIANT-1 won’t replace an existing key or import a key from another location.",
            );
            ui.add_space(6.);
            ui.label("Current access lasts until you quit. These choices take effect when you reopen VARIANT-1. The app won’t restart automatically.");
            ui.add_space(10.);
            let (back, save) = ui
                .horizontal_wrapped(|ui| {
                    (
                        button(ui, manager, "Cancel", true),
                        button(ui, manager, confirm, true),
                    )
                })
                .inner;
            if back {
                panel.back_from_access();
            } else if save {
                return panel.confirm_access(now);
            }
            return None;
        }
        Stage::AccessUnavailable => {}
        _ => return None,
    }
    ui.add_space(8.);
    ui.horizontal_wrapped(|ui| {
        if button(ui, manager, "Back to accounts", true) {
            panel.back_from_access();
        } else if button(ui, manager, "Refresh access", true) {
            return panel.open_access(now);
        }
        None
    })
    .inner
}
