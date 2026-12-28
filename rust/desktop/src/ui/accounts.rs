mod access;
mod endpoints;
mod foundry;
mod keys;
mod links;
#[cfg(test)]
mod tests;
use super::*;
use crate::accounts::{Accounts, Action, Connection, Helper, Provider, Stage, Status};
use crate::ui::local_models::rows as model_rows;
use std::time::Instant;

fn button(ui: &mut Ui, m: &mut sidebar::Manager, name: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(name));
    m.watch(name, &response);
    response.clicked()
}

fn status_text(status: Option<&Status>) -> (&'static str, Color32) {
    match status {
        Some(s) if !s.available && s.stored => ("Saved · unavailable", MUTED),
        Some(s) if s.available && s.usable && s.connected => ("Connected", GREEN),
        Some(s) if s.available && s.needs_refresh => ("Refresh needed", PAPER),
        Some(s) if s.available && s.stored => ("Saved · inactive", MUTED),
        Some(s) if s.available => ("Signed out", MUTED),
        _ => ("Unavailable", MUTED),
    }
}

fn desktop_service(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    helper: Helper,
    state: Connection,
    uses_key: bool,
) -> bool {
    let mut check = false;
    ui.separator();
    model_rows::split(
        ui,
        156.,
        |ui| {
            ui.strong(helper.label()).on_hover_text(helper.endpoint());
            model_rows::meta(ui, helper.endpoint());
        },
        |ui| {
            if state != Connection::Disabled {
                let label = if uses_key {
                    "Review key use…"
                } else {
                    "Check models"
                };
                let button = ui.button(label).on_hover_text(helper.endpoint());
                manager.watch(helper.label(), &button);
                check = button.clicked();
            }
        },
    );
    match state {
        Connection::Unchecked => {
            ui.weak(match helper {
                Helper::Ollama => "List cloud models from the running Ollama app on this computer.",
                Helper::Hermes => {
                    "Check your running Hermes proxy on port 8645. Sign in to Nous through Hermes."
                }
                Helper::LmStudio => {
                    "Check that LM Studio is running on this computer and owns port 1234."
                }
            });
        }
        Connection::Disabled => {
            ui.weak("Check the saved provider settings before using this app.");
        }
        Connection::Listed => {
            ui.colored_label(
                GREEN,
                if helper == Helper::LmStudio {
                    "Local models listed"
                } else {
                    "Cloud models listed"
                },
            );
            ui.weak(
                "Supported models appear in the picker. Access is checked when you use a model.",
            );
        }
        Connection::Unavailable => {
            ui.label(match helper {
                Helper::Ollama => "Couldn’t list cloud models. Open Ollama, sign in and check again.",
                Helper::Hermes => "Couldn’t list models. Check that your Hermes proxy is running and signed in to Nous.",
                Helper::LmStudio => "Couldn’t list models. Check your LM Studio server and its access settings.",
            });
        }
    }
    check
}

fn rows(
    ui: &mut Ui,
    panel: &mut Accounts,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    if panel.welcome {
        model_rows::inset(ui, |ui| {
            ui.strong("You’re using your ChatGPT plan");
            ui.label("Choose a ChatGPT model to send requests directly to OpenAI. Usage can draw on your plan or available credits.");
            ui.horizontal_wrapped(|ui| {
                links::usage(ui);
                if button(ui, manager, "Got it", true) {
                    panel.welcome = false;
                }
            });
        });
        return None;
    }
    forms::section(ui, "Manage access");
    let (access, keys, custom, refresh) = ui
        .horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.;
            let mut link = |ui: &mut Ui, caption: &str, watch: &str, enabled: bool| {
                let r = ui
                    .add_enabled(enabled, Button::new(caption))
                    .on_hover_cursor(CursorIcon::PointingHand);
                manager.watch(watch, &r);
                r.clicked()
            };
            let access = link(ui, "Credential access", "Credential access…", true);
            let keys = link(ui, "API keys", "Provider API keys…", !panel.keys.is_empty());
            let custom = link(ui, "Custom endpoints", "Custom endpoints…", true);
            let (r, _) = ui.allocate_exact_size(Vec2::splat(28.), Sense::hover());
            let reload = tool(ui, "Refresh accounts", r, Icon::Refresh, false);
            manager.watch("Refresh accounts", &reload);
            (access, keys, custom, reload.clicked())
        })
        .inner;
    if access {
        return panel.open_access(now);
    }
    if keys {
        panel.notice = None;
        panel.stage = Stage::Keys(String::new());
        return None;
    }
    if custom {
        return panel.open_endpoints(now);
    }
    if refresh {
        return panel.reload(now);
    }
    subscription(ui, panel, manager, now);
    legacy(ui, panel, manager, now);
    if panel.keys.is_empty() {
        ui.weak("For API keys, enable Model providers in Credential access and restart VARIANT-1.");
    } else if panel
        .keys
        .iter()
        .any(|profile| matches!(profile.id, "opencode-go" | "minimax" | "minimax-cn"))
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Plan keys").color(SECONDARY));
            for id in ["opencode-go", "minimax", "minimax-cn"] {
                if let Some(profile) = panel.keys.iter().find(|profile| profile.id == id)
                    && button(ui, manager, profile.name, true)
                {
                    panel.notice = None;
                    panel.stage = Stage::ManageKeys(profile.id);
                }
            }
        });
        ui.weak("The provider decides what your plan covers. Keys can also spend credits or incur charges.");
    }
    links::plans(ui);
    if panel.foundry.is_some() {
        forms::section(ui, "Azure deployment");
    }
    if panel.foundry.is_some() && foundry::row(ui, panel, manager, now) {
        return None;
    }
    if Helper::ALL.into_iter().any(|h| panel.helper(h).is_some()) {
        forms::section(ui, "Desktop connections");
    }
    for helper in Helper::ALL {
        if let Some(state) = panel.helper(helper)
            && desktop_service(ui, manager, helper, state, panel.uses_saved_key(helper))
        {
            return panel.check_helper(helper, now);
        }
    }
    None
}

pub(in crate::ui) fn chatgpt_usage(ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.;
        ui.spacing_mut().interact_size.y = 26.;
        ui.set_min_height(26.);
        ui.label(RichText::new("Using ChatGPT plan").size(12.).color(PAPER));
        links::usage(ui);
    });
}

fn subscription(ui: &mut Ui, panel: &mut Accounts, manager: &mut sidebar::Manager, now: Instant) {
    forms::section(ui, "Subscription sign-in");
    let provider = Provider::ChatGpt;
    let status = panel.status(provider);
    let (label, color) = status_text(status);
    let available = status.is_some_and(|s| s.available);
    let stored = status.is_some_and(|s| s.stored);
    let can_check = status.is_some_and(|s| s.available && s.connected);
    let active = status.and_then(|s| s.registrations.iter().find(|r| r.active));
    let mut action = None;
    model_rows::split(
        ui,
        207.,
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("ChatGPT")
                        .font(forms::strong(ui, 14.))
                        .color(PAPER),
                );
                ui.label(RichText::new(label).monospace().size(11.5).color(color));
            });
            if let Some(active) = active {
                model_rows::meta(ui, format!("VARIANT-1 · {}", active.id));
            } else {
                model_rows::meta(ui, "VARIANT-1 → OpenAI");
            }
        },
        |ui| {
            if !stored && button(ui, manager, "Continue with ChatGPT", available) {
                action = Some(Action::Connect);
            }
            if stored {
                let off = ui.add_enabled(available, Button::new("Disconnect…"));
                manager.watch("Disconnect ChatGPT", &off);
                if off.clicked() {
                    action = Some(Action::Disconnect);
                }
                if can_check {
                    let check = ui.button("Check…");
                    manager.watch("Check ChatGPT…", &check);
                    if check.clicked() {
                        action = Some(Action::Check);
                    }
                }
            }
        },
    );
    if !available {
        ui.weak("Requires a compatible host. Enable Model providers in Credential access and restart VARIANT-1.");
    } else if stored && !can_check {
        ui.label("This sign-in is inactive. Disconnect it before signing in again.");
        links::usage(ui);
    } else if stored {
        if status.is_some_and(|s| s.usable) {
            chatgpt_usage(ui);
        } else {
            links::usage(ui);
        }
        ui.weak("ChatGPT models use your plan or credits. Disconnect to switch accounts.");
    } else {
        ui.weak("For eligible Plus and Pro accounts. ChatGPT models use your plan or credits. OpenAI API keys have separate billing.");
    }
    if let Some(action) = action {
        panel.review(provider, action, now);
    }
}

fn legacy(ui: &mut Ui, panel: &mut Accounts, manager: &mut sidebar::Manager, now: Instant) {
    let mut first = true;
    for provider in Provider::ALL {
        if provider == Provider::ChatGpt {
            continue;
        }
        let Some(status) = panel.status(provider) else {
            continue;
        };
        if first {
            forms::section(ui, "Previous sign-ins");
            ui.weak("These saved connections are inactive. You can remove their credentials from this profile.");
            first = false;
        }
        if model_rows::split(
            ui,
            126.,
            |ui| {
                ui.strong(provider.label());
            },
            |ui| {
                let response = ui.add_enabled(status.available, Button::new("Disconnect…"));
                manager.watch(&format!("Disconnect {}", provider.label()), &response);
                response.clicked()
            },
        ) {
            panel.review(provider, Action::Disconnect, now);
        }
    }
}

fn review_text(ui: &mut Ui, review: &mut crate::accounts::Review) -> &'static str {
    match review.action {
        Action::Check => {
            ui.label("Request the model list from OpenAI with this ChatGPT sign-in. This check sends no chat messages and runs no inference.");
            "Check models"
        }
        Action::Disconnect => {
            ui.label("Remove this sign-in from all chats in this profile. This does not cancel a subscription.");
            match review.provider {
                Provider::ChatGpt if review.status.local_removal_only => {
                    ui.label("VARIANT-1 can’t verify this sign-in. This only removes the local grant. Nothing will be sent to OpenAI.");
                    ui.weak("Verified registrations stay available. Review remaining app access in ChatGPT settings.");
                    return "Remove locally";
                }
                Provider::ChatGpt => {
                    ui.label("VARIANT-1 asks OpenAI to revoke access only for a verified sign-in with a refresh token. A damaged sign-in is removed locally only.");
                    ui.weak("Remote revocation may be unconfirmed. Check app access in ChatGPT settings. Verified app registrations stay available for signing in again.");
                }
                Provider::Workspace => {
                    ui.weak("This removes the local connection only. Revoke remote access in OpenCode Console. Go and Zen API keys stay separate.");
                }
                Provider::Xai => {
                    ui.weak("This removes the local connection only. Dormant keys stay inactive. An explicitly selected paid API key remains separate.");
                }
                _ => {
                    ui.weak("Check your account at the provider to revoke any remaining access.");
                }
            }
            "Disconnect account"
        }
        Action::Connect => {
            model_rows::inset(ui, |ui| {
                model_rows::value(ui, "App", "VARIANT-1");
                model_rows::value(ui, "Sign in", "auth.openai.com");
                model_rows::value(ui, "Inference", "api.openai.com/v1");
            });
            ui.label("OpenAI will ask to share your profile and email, and to allow ongoing use of your ChatGPT plan or credits. VARIANT-1 uses an installation ID for this profile. Chats in the profile share the sign-in.");
            ui.weak("Only ChatGPT models use this connection. A separate API key is never needed for this sign-in.");
            if !review.status.registrations.is_empty() {
                ui.label("App registration");
                let label = if review.registration_id.is_empty() {
                    "New registration".to_owned()
                } else {
                    format!("Saved · {}", review.registration_id)
                };
                ComboBox::from_id_salt("chatgpt-registration")
                    .selected_text(label)
                    .width(ui.available_width().min(242.))
                    .show_ui(ui, |ui| {
                        for r in &review.status.registrations {
                            ui.selectable_value(
                                &mut review.registration_id,
                                r.id.clone(),
                                format!("Saved · {}", r.id),
                            );
                        }
                        if review.status.registrations.len() < crate::accounts::MAX_REGISTRATIONS {
                            ui.selectable_value(
                                &mut review.registration_id,
                                String::new(),
                                "New registration",
                            );
                        }
                    });
                ui.weak(if review.status.registrations.len()>=crate::accounts::MAX_REGISTRATIONS {
                    "This profile has 32 registrations. Sign in with a previously registered account."
                } else {
                    "Use the same ChatGPT account for a saved registration. For another account, choose New registration."
                });
            }
            ui.label("Next, open a private link in your default browser on this computer.");
            "Request private link"
        }
    }
}

fn actions(
    ui: &mut Ui,
    panel: &mut Accounts,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    if let Some(note) = panel.notice {
        ui.colored_label(PAPER, note);
        if note == crate::accounts::PLAN_REQUIRED {
            links::usage(ui);
        }
        ui.add_space(4.);
    }
    let mut command = None;
    match &mut panel.stage {
        Stage::Checking { .. } => {
            ui.weak("Checking accounts…");
        }
        Stage::CheckingHelper { helper, .. } => {
            ui.strong(helper.label());
            ui.weak("Checking available models…");
        }
        Stage::Ready => return rows(ui, panel, manager, now),
        Stage::Endpoints(_) => return endpoints::actions(ui, panel, manager, now),
        Stage::ReadingAccess { .. }
        | Stage::EditAccess(_)
        | Stage::ReviewAccess { .. }
        | Stage::SavingAccess { .. }
        | Stage::AccessUnavailable => {
            return access::actions(ui, panel, manager, now);
        }
        Stage::Keys(_)
        | Stage::ManageKeys(_)
        | Stage::ReviewKey(_)
        | Stage::SavingKey { .. }
        | Stage::ReviewGo { .. }
        | Stage::ListingGo { .. } => {
            return keys::actions(ui, panel, manager, now);
        }
        Stage::EditFoundry(_) | Stage::ReviewFoundry(_) | Stage::SavingFoundry { .. } => {
            return foundry::actions(ui, panel, manager, now);
        }
        Stage::ReviewLmStudio { .. } => {
            ui.strong("Use your saved LM Studio key?");
            model_rows::inset(ui, |ui| {
                model_rows::value(ui, "Server", Helper::LmStudio.endpoint())
            });
            ui.add_space(6.);
            ui.label("Verify that the LM Studio server you control is listening at this address. VARIANT-1 can’t verify which app is listening.");
            ui.label("VARIANT-1 will send your saved LM Studio API key to this server to list models. Chats using these models will send the key and their requests to the same server.");
            ui.add_space(10.);
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button("Cancel");
                manager.watch("Cancel key review", &cancel);
                let confirm = ui.add(
                    Button::new(RichText::new("Use saved key").color(INK).strong()).fill(PAPER),
                );
                manager.watch("Use saved key", &confirm);
                if cancel.clicked() {
                    command = panel.cancel(now);
                } else if confirm.clicked() {
                    command = panel.confirm_lm_studio(now);
                }
            });
        }
        Stage::Uncertain => {
            if ui.button("Refresh accounts").clicked() {
                command = panel.reload(now);
            }
        }
        Stage::Review(review) => {
            let disconnect = review.action == Action::Disconnect;
            let title = match review.action {
                Action::Connect => "Continue with",
                Action::Disconnect => "Disconnect",
                Action::Check => "Check",
            };
            ui.strong(format!("{title} {}?", review.provider.label()));
            ui.add_space(6.);
            let confirm_text = review_text(ui, review);
            ui.add_space(10.);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Cancel").clicked() {
                    command = panel.cancel(now);
                }
                let confirm = ui.add(
                    Button::new(RichText::new(confirm_text).color(INK).strong()).fill(
                        if disconnect {
                            Color32::LIGHT_RED
                        } else {
                            PAPER
                        },
                    ),
                );
                manager.watch("Confirm account change", &confirm);
                if confirm.clicked() {
                    command = panel.confirm(now);
                }
            });
        }
        Stage::Waiting {
            review,
            verification,
            deadline,
            ..
        } => {
            ui.strong(review.provider.label());
            if review.action == Action::Check {
                ui.weak("Checking available models…");
                return None;
            }
            if review.action == Action::Disconnect {
                ui.weak("Disconnecting account…");
                return None;
            }
            if let Some(verification) = verification {
                ui.label("Sign in at auth.openai.com on this computer. Approve access only if you see VARIANT-1.");
                ui.add_space(6.);
                if button(
                    ui,
                    manager,
                    "Open ChatGPT sign-in ↗",
                    verification.expires > now,
                ) {
                    panel.notice = Some(if links::authorization(verification) {
                        "Finish signing in with OpenAI, then return here."
                    } else {
                        "Couldn’t open the default browser. Check your browser settings and try again."
                    });
                }
                let left = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .div_ceil(1000);
                ui.weak(format!(
                    "Expires in {}m {}s. Keep this window open.",
                    left / 60,
                    left % 60
                ));
                ui.add_space(5.);
            } else {
                ui.weak("Requesting sign-in details…");
            }
            let cancel = ui.button("Cancel sign-in");
            manager.watch("Cancel sign-in", &cancel);
            if cancel.clicked() {
                command = panel.cancel(now);
            }
        }
        Stage::Canceling { .. } => {
            ui.weak("Canceling sign-in…");
        }
    }
    command
}

impl Desktop {
    pub(super) fn account_commands(
        &mut self,
        reply: crate::accounts::Reply,
        now: Instant,
    ) -> [Option<Value>; 2] {
        let (command, refresh) = if let Some(panel) = &mut self.accounts {
            let command = panel.receive(reply, now);
            (command, panel.take_model_refresh())
        } else {
            (
                None,
                self.settings_receipts
                    .account_reply(&mut self.deck, Some(reply), now),
            )
        };
        let options = (refresh && self.deck.ready()).then(|| self.deck.refresh_models());
        [options, command]
    }

    pub(super) fn account_settings(&mut self, ui: &mut Ui) -> Option<Value> {
        let Some(panel) = &mut self.accounts else {
            return None;
        };
        let now = Instant::now();
        if let Some(command) = panel.tick(now) {
            return Some(command);
        }
        if self.settings.credential_access && matches!(panel.stage, Stage::Ready | Stage::Uncertain)
        {
            self.settings.credential_access = false;
            if let Some(read) = panel.open_access(now) {
                return Some(read);
            }
        }
        actions(ui, panel, &mut self.manager, now)
    }

    pub(super) fn sync_accounts(&mut self, ctx: &Context, visible: bool) {
        let now = Instant::now();
        if !visible || !self.settings.open || !self.settings.accounts || self.deck.epoch == 0 {
            self.settings.accounts = false;
            self.settings.go_models = false;
            if let Some(mut panel) = self.accounts.take() {
                let cancel = panel.cancel(now);
                self.settings_receipts.hold_account(panel, self.deck.epoch);
                self.post(cancel);
            }
        } else if let Some(panel) = &self.accounts {
            if !matches!(
                panel.stage,
                Stage::Ready | Stage::Uncertain | Stage::Keys(_) | Stage::ManageKeys(_)
            ) {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        } else {
            let (panel, command) = if std::mem::take(&mut self.settings.go_models) {
                Accounts::open_go(now)
            } else {
                Accounts::open(now)
            };
            self.accounts = Some(panel);
            self.post(Some(command));
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}
