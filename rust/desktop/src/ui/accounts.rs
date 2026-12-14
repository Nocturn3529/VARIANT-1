mod access;
mod endpoints;
mod foundry;
mod keys;
use super::*;
use crate::accounts::{Accounts, Action, Connection, Helper, Provider, Stage, Status};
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
    ui.add_space(5.);
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(helper.label()).on_hover_text(helper.endpoint());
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
    });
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
    let (access, keys, custom, refresh) = ui
        .horizontal_wrapped(|ui| {
            ui.weak("Shared by chats in this profile.");
            (
                button(ui, manager, "Credential access…", true),
                button(ui, manager, "Provider API keys…", !panel.keys.is_empty()),
                button(ui, manager, "Custom endpoints…", true),
                button(ui, manager, "Refresh accounts", true),
            )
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
    if panel.keys.is_empty() {
        ui.weak("For provider keys, check Credential access → Model providers. Reopen VARIANT-1 after changing access.");
    }
    if panel.foundry.is_some() && foundry::row(ui, panel, manager, now) {
        return None;
    }
    for helper in Helper::ALL {
        if let Some(state) = panel.helper(helper)
            && desktop_service(ui, manager, helper, state, panel.uses_saved_key(helper))
        {
            return panel.check_helper(helper, now);
        }
    }
    let mut disabled = false;
    for provider in Provider::ALL {
        let status = panel.status(provider);
        #[cfg(all(unix, not(feature = "bundled")))]
        if provider == Provider::Google && status.is_none() {
            continue;
        }
        if provider == Provider::Workspace && status.is_none() {
            continue;
        }
        #[cfg(not(feature = "bundled"))]
        if provider == Provider::Xai && status.is_none() {
            continue;
        }
        let (label, color) = status_text(status);
        ui.add_space(5.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(provider.label());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.colored_label(color, label);
            });
        });
        if let Some(status) = status.filter(|s| s.available) {
            let stored = status.stored;
            #[cfg(all(unix, not(feature = "bundled")))]
            let can_check = provider == Provider::Google && stored && status.connected;
            let buttons = |ui: &mut Ui| {
                let connect = ui.button(if stored {
                    "Sign in again…"
                } else {
                    "Connect…"
                });
                manager.watch(provider.label(), &connect);
                if connect.clicked() {
                    panel.review(provider, Action::Connect, now);
                }
                #[cfg(all(unix, not(feature = "bundled")))]
                if can_check && button(ui, manager, "Check Google AI…", true) {
                    panel.review(provider, Action::CheckGoogle, now);
                }
                if stored {
                    let disconnect = ui.button("Disconnect…");
                    manager.watch(&format!("Disconnect {}", provider.label()), &disconnect);
                    if disconnect.clicked() {
                        panel.review(provider, Action::Disconnect, now);
                    }
                }
            };
            let wide = ui.available_width() >= 480.;
            #[cfg(all(unix, not(feature = "bundled")))]
            let wide = wide && (!can_check || ui.available_width() >= 620.);
            if wide {
                ui.horizontal(|ui| {
                    ui.small(provider.domain());
                    ui.with_layout(Layout::right_to_left(Align::Center), buttons);
                });
            } else {
                ui.small(provider.domain());
                ui.horizontal_wrapped(buttons);
            }
        } else {
            ui.small(provider.domain());
            disabled = true;
        }
    }
    ui.add_space(4.);
    ui.separator();
    if disabled {
        ui.weak(
            "Sign-in requires a supported host and credential storage enabled for this profile.",
        );
    }
    None
}

fn review_text(ui: &mut Ui, review: &crate::accounts::Review) -> &'static str {
    let disconnect = review.action == Action::Disconnect;
    #[cfg(not(feature = "bundled"))]
    if let Some(personal) = review.status.personal {
        ui.label("For personal use only. This affects all chats using xAI in this profile.");
        ui.label(personal.description());
        if disconnect {
            ui.label("Remove your saved xAI subscription sign-in from this profile.");
            if personal.key_after_disconnect {
                ui.colored_label(Color32::LIGHT_RED, "After disconnecting, xAI requests can use your saved API key and incur charges.");
                return "Disconnect and allow API key";
            }
            return "Disconnect subscription";
        }
        ui.label("Request a private link and complete sign-in on this computer. The app will listen for the reply on this computer for up to five minutes.");
        if review.status.stored {
            ui.label("Signing in will replace the saved subscription.");
        }
        return "Get my personal sign-in link";
    }
    #[cfg(all(unix, not(feature = "bundled")))]
    if let Some(client) = &review.status.google_client {
        ui.small("OAuth client");
        ui.add(Label::new(RichText::new(client).monospace()).wrap());
        if review.action == Action::CheckGoogle {
            ui.label("Use this account to check available models at daily-cloudcode-pa.googleapis.com. This may refresh the saved sign-in. No chat messages are sent.");
            return "Check available models";
        }
        if disconnect {
            ui.label("Remove this sign-in from the profile. Chats using this Google AI account will need a new sign-in. Manage Google permissions and enrollment separately in your Google account.");
            return "Disconnect Google AI";
        }
        ui.label("Sign in with the configured Google client on this computer. Google will ask for offline access to your Cloud Platform resources, email and profile, plus logging and experiment settings.");
        ui.label("Use the private link within ten minutes. The app listens on a local port for your reply.");
        if review.status.stored {
            ui.label("Completing sign-in replaces this profile’s saved Google AI account.");
        }
        return "Get private sign-in link";
    }
    if review.provider == Provider::Workspace {
        ui.add(Label::new(RichText::new(crate::accounts::workspace::BASE).monospace()).wrap());
        ui.label("This sign-in is separate from your CLI account and OpenCode API keys.");
        if disconnect {
            ui.label("Remove this workspace from this profile and ask OpenCode to revoke its token. Chats using the workspace will need a new sign-in.");
            return "Disconnect workspace";
        }
        ui.label("Request a device code from OpenCode Console. Verify the workspace in your browser. Only supported models appear for individual chats.");
        if review.status.stored {
            ui.label("Signing in again replaces the saved workspace sign-in.");
        }
        return "Request code";
    }
    if disconnect {
        ui.label("This removes the saved sign-in from this profile. All chats using this account will need to sign in again.");
        return "Disconnect account";
    }
    if review.provider == Provider::Codex {
        ui.label("Request a code from OpenAI to sign in with ChatGPT. This sign-in is shared by chats in this profile. Your Codex CLI sign-in stays separate.");
    } else {
        ui.label("Request a device code from MiniMax. Use the address and code in your browser to save the sign-in for all chats in this profile.");
    }
    if review.status.stored {
        ui.label("Signing in will replace the saved account for this provider.");
    }
    "Request code"
}

fn actions(
    ui: &mut Ui,
    panel: &mut Accounts,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    if let Some(note) = panel.notice {
        ui.colored_label(PAPER, note);
        ui.add_space(4.);
    }
    let mut command = None;
    match &panel.stage {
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
        Stage::Keys(_) | Stage::ManageKeys(_) | Stage::ReviewKey(_) | Stage::SavingKey { .. } => {
            return keys::actions(ui, panel, manager, now);
        }
        Stage::EditFoundry(_) | Stage::ReviewFoundry(_) | Stage::SavingFoundry { .. } => {
            return foundry::actions(ui, panel, manager, now);
        }
        Stage::ReviewLmStudio { .. } => {
            ui.strong("Use your saved LM Studio key?");
            ui.monospace(Helper::LmStudio.endpoint());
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
            let provider = review.provider;
            let disconnect = review.action == Action::Disconnect;
            let title = if disconnect {
                "Disconnect"
            } else {
                "Connect to"
            };
            #[cfg(all(unix, not(feature = "bundled")))]
            let title = if review.action == Action::CheckGoogle {
                "Check"
            } else {
                title
            };
            ui.strong(format!("{title} {}?", provider.label()));
            ui.small(provider.domain());
            ui.add_space(6.);
            let confirm_text = review_text(ui, review);
            #[cfg(all(unix, not(feature = "bundled")))]
            if provider == Provider::Google
                && review.action == Action::Connect
                && let Stage::Review(choice) = &mut panel.stage
            {
                ui.add_space(6.);
                let enroll = ui.checkbox(
                    &mut choice.allow_free_enrollment,
                    "Allow free-tier enrollment if this Google account is eligible",
                );
                manager.watch("Google free enrollment", &enroll);
                ui.small("Optional. Canceling sign-in won’t undo enrollment that Google has already accepted.");
            }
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
            #[cfg(all(unix, not(feature = "bundled")))]
            if review.action == Action::CheckGoogle {
                ui.weak("Checking Google AI models…");
                return None;
            }
            if review.action == Action::Disconnect {
                ui.weak("Disconnecting account…");
                return None;
            }
            if let Some(verification) = verification {
                ui.label(if verification.code.is_some() {
                    "Open this address in your browser and verify the code."
                } else {
                    "Select the full link and open it in a browser on this computer. Keep the link private."
                });
                ui.add_space(4.);
                ui.add(
                    Label::new(
                        RichText::new(verification.address.as_str())
                            .monospace()
                            .color(PAPER),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.add_space(6.);
                if let Some(code) = &verification.code {
                    Frame::new()
                        .fill(INK)
                        .corner_radius(6.)
                        .inner_margin(10)
                        .show(ui, |ui| {
                            ui.add(
                                Label::new(
                                    RichText::new(code.as_str()).monospace().size(20.).strong(),
                                )
                                .wrap()
                                .selectable(true),
                            );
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
    pub(super) fn account_settings(&mut self, ui: &mut Ui) -> Option<Value> {
        let Some(panel) = &mut self.accounts else {
            return None;
        };
        let now = Instant::now();
        if let Some(command) = panel.tick(now) {
            return Some(command);
        }
        actions(ui, panel, &mut self.manager, now)
    }

    pub(super) fn sync_accounts(&mut self, ctx: &Context, visible: bool) {
        let now = Instant::now();
        if !visible
            || !self.settings.open
            || !self.settings.accounts
            || self.deck.epoch == 0
            || self.config.runtime != Runtime::Native
        {
            self.settings.accounts = false;
            if let Some(mut panel) = self.accounts.take() {
                self.post(panel.cancel(now));
            }
        } else if let Some(panel) = &self.accounts {
            if !matches!(
                panel.stage,
                Stage::Ready | Stage::Uncertain | Stage::Keys(_) | Stage::ManageKeys(_)
            ) {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        } else {
            let (panel, command) = Accounts::open(now);
            self.accounts = Some(panel);
            self.post(Some(command));
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}
