use super::*;
use crate::local_server::{Action, Panel, Review, Stage};
use crate::ui::local_models::rows as model_rows;

fn details(ui: &mut Ui, review: &Review) {
    let runtime = match review.runtime_id.as_str() {
        "mlx" => "MLX",
        "vllm" => "vLLM",
        "sglang" => "SGLang",
        _ => "OpenAI compatible",
    };
    model_rows::inset(ui, |ui| {
        model_rows::value(ui, "Runtime", runtime);
        model_rows::value(
            ui,
            "Context window",
            &format!("{} tokens", review.context_size),
        );
        model_rows::value(ui, "Server", &review.endpoint);
        model_rows::value(ui, "Model", &review.model);
    });
}

fn control(ui: &mut Ui, manager: &mut sidebar::Manager, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(label));
    manager.watch(label, &response);
    response.clicked()
}

pub(super) fn draw(
    ui: &mut Ui,
    panel: &mut Panel,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let now = Instant::now();
    panel.tick(deck, now);
    let mut action = None;
    forms::section(ui, "Current chat");
    ui.add(Label::new(deck.title()).wrap().selectable(true));
    ui.add_space(4.);
    ui.separator();
    let mut refresh = true;
    match &panel.stage {
        Stage::Reading => {
            ui.weak("Reading settings…");
            refresh = false;
        }
        Stage::Unavailable(hint) => {
            ui.label(*hint);
            ui.weak("This view uses an existing MLX, vLLM, SGLang or OpenAI-compatible server on this computer. It won’t start a process or scan local ports.");
        }
        Stage::Notice(message) => {
            ui.label(*message);
        }
        Stage::Offer {
            review,
            attached,
            confirming,
        } => {
            let ready = panel.idle(deck);
            if *confirming {
                ui.strong(if *attached {
                    "Disconnect this chat?"
                } else {
                    "Switch this chat to the local model?"
                });
            } else {
                model_rows::status(
                    ui,
                    if *attached {
                        "Connected for this chat"
                    } else {
                        "Disconnected"
                    },
                    *attached,
                );
            }
            details(ui, review);
            if *attached {
                ui.label("Disconnecting closes this chat’s connection. The model stays selected but unavailable until you connect again or choose another model. The server keeps running.");
            } else if *confirming {
                ui.label("Verify that you trust the process listening at this address. Connect checks /v1/models once, without a key, and selects this model for this chat only.");
                ui.label("Future requests can include chat history and attachments. After switching chats or losing the connection, you’ll need to connect again. There’s no automatic fallback.");
            } else {
                ui.label("This server is managed outside VARIANT-1. Reviewing its settings won’t contact it.");
            }
            let seconds = panel
                .expires()
                .saturating_duration_since(now)
                .as_millis()
                .div_ceil(1000);
            model_rows::meta(ui, format!("Review expires in {seconds} s"));
            if !ready {
                ui.weak("Finish the active work in this chat before changing servers.");
            }
            if *confirming {
                refresh = false;
                ui.horizontal_wrapped(|ui| {
                    if control(ui, manager, "Cancel", true) {
                        action = Some(Action::Cancel);
                    }
                    let label = if *attached {
                        "Disconnect chat"
                    } else {
                        "Connect for this chat"
                    };
                    if control(ui, manager, label, ready && seconds > 0) {
                        action = Some(Action::Confirm);
                    }
                });
            } else {
                let label = if *attached {
                    "Review disconnect…"
                } else {
                    "Review connection…"
                };
                if control(ui, manager, label, ready && seconds > 0) {
                    action = Some(Action::Review);
                }
            }
        }
        Stage::Applying { connect, .. } => {
            ui.weak(if *connect {
                "Checking the selected model…"
            } else {
                "Disconnecting…"
            });
            refresh = false;
        }
        Stage::Saved { attached } => {
            let message = if *attached {
                "Connection confirmed for this chat. Refresh to check its status."
            } else {
                "Disconnected. Reconnect or choose another model to continue chatting."
            };
            ui.label(message);
        }
    }
    if refresh {
        ui.add_space(8.);
        ui.separator();
    }
    if refresh && control(ui, manager, "Refresh server settings", true) {
        action = Some(Action::Refresh);
    }
    panel.act(deck, action?, Instant::now())
}
