mod queue;
mod review;
mod sources;
#[cfg(test)]
mod tests;

use super::*;

#[cfg(feature = "smoke")]
impl Settings {
    pub(crate) fn plugin_step(&self) -> Option<&'static str> {
        let p = self.plugins.as_ref()?;
        if p.pending.is_some() {
            return Some("waiting");
        }
        let Some(view) = &p.inventory else {
            return Some(if p.notice.starts_with("No changes made.") {
                "declined"
            } else {
                "failed"
            });
        };
        let [row] = view.rows.as_slice() else {
            return Some("unexpected");
        };
        if row["package_id"] != "local.skill-demo" || row["active_digest"] != "" {
            return Some("unexpected");
        }
        if view.sources.is_some() && row["folder"] == "Demo 2" && row["version"] == "2.0.0" {
            return Some(if p.selection == Some((0, Action::Install)) {
                "install"
            } else {
                "folder"
            });
        }
        if view.inspect && row["version"] == "1.0.0" && row["pins"] == 0 && row["dev_mounts"] == 0 {
            return Some(if p.selection == Some((0, Action::Enable)) {
                "enable"
            } else {
                "installed"
            });
        }
        Some("unexpected")
    }
}
use crate::deck::string;
use review::{Action, Review, SCHEMA};

const LIMIT: Duration = Duration::from_secs(15);
const UNCONFIRMED: &str =
    "Change unconfirmed. Refresh to check the installed versions before making another change.";
const UNAVAILABLE: &str = "Couldn’t verify the installed plugins. Select Refresh to check again.";
const EXPIRED: &str = "Review expired. Refresh to check the current versions.";

struct Pending {
    operation: &'static str,
    id: String,
    started: Instant,
    receipt: Option<Value>,
}

pub(super) struct Panel {
    viewer: String,
    filter: String,
    epoch: u64,
    installed: bool,
    queue_available: bool,
    queue: Option<queue::Review>,
    pending: Option<Pending>,
    inventory: Option<Review>,
    selection: Option<(usize, Action)>,
    notice: &'static str,
    pub serial: u64,
}

impl Panel {
    #[cfg(target_os = "macos")]
    pub(super) fn listing(&self) -> bool {
        self.inventory.is_some() && self.pending.is_none() && self.selection.is_none()
    }

    pub(super) fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| {
            p.receipt
                .as_ref()
                .is_some_and(|r| r["changed"] == true || r["cancelled"] == true)
        })
    }

    pub(super) fn background(&mut self, now: Instant) -> Option<&'static str> {
        self.expire(now);
        (!self.saving()).then_some(self.notice)
    }

    pub(super) fn new(deck: &Deck) -> Option<Self> {
        if !(deck.plugin_review || deck.plugin_queue) || !deck.ready() {
            return None;
        }
        Some(Self {
            viewer: deck.active.clone(),
            filter: String::new(),
            epoch: deck.epoch,
            installed: deck.plugin_review,
            queue_available: deck.plugin_queue,
            queue: None,
            pending: None,
            inventory: None,
            selection: None,
            notice: "",
            serial: 0,
        })
    }

    pub(super) fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        let mut panel = Self::new(deck)?;
        let read = panel.refresh(now)?;
        Some((panel, read))
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        self.installed == deck.plugin_review
            && self.queue_available == deck.plugin_queue
            && deck.ready()
            && deck.active == self.viewer
            && self.epoch == deck.epoch
    }

    fn reset(&mut self, notice: &'static str) {
        self.pending = None;
        self.selection = None;
        self.inventory = None;
        self.queue = None;
        self.notice = notice;
        self.serial = self.serial.wrapping_add(1);
    }

    fn refresh(&mut self, now: Instant) -> Option<Value> {
        if !self.installed || self.pending.is_some() {
            return None;
        }
        self.reset("");
        let id = Uuid::new_v4().to_string();
        let query = json!({"type":"extension-v2:review","chat_id":self.viewer,"request_id":id});
        self.pending = Some(Pending {
            operation: "review",
            id,
            started: now,
            receipt: None,
        });
        Some(query)
    }

    fn expire(&mut self, now: Instant) {
        if let Some(pending) = &self.pending
            && now.duration_since(pending.started) >= LIMIT
        {
            self.reset(pending.failure());
        } else if self.queue.as_ref().is_some_and(|q| q.deadline <= now) {
            self.reset(queue::EXPIRED);
        } else if self.inventory.as_ref().is_some_and(|r| r.deadline <= now) {
            self.reset(EXPIRED);
        }
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        let Some(p) = self
            .pending
            .as_ref()
            .filter(|p| value["request_id"] == p.id)
        else {
            return false;
        };
        self.reset(p.failure());
        true
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) {
        self.expire(now);
        let Some(p) = self
            .pending
            .as_ref()
            .filter(|p| value["request_id"] == p.id)
        else {
            return;
        };
        let result = &value["result"];
        if value["chat_id"] != self.viewer
            || value["operation"] != p.operation
            || value["schema"] != "variant1.extension-command.v2"
            || value["type"] != "extension-v2:accepted"
        {
            self.failed(value);
        } else if p.operation == "review-queued" {
            let queue = queue::Review::parse(result, p.started, now);
            self.reset(if queue.is_some() {
                ""
            } else {
                queue::UNAVAILABLE
            });
            self.queue = queue;
        } else if let Some(expected) = &p.receipt {
            let notice = if result != expected {
                p.failure()
            } else if p.operation == "cancel-queued" {
                "Queued request cancelled. Review queued requests again to see the latest list."
            } else if result["changed"] == false {
                "No changes made. Refresh for a new review."
            } else if p.operation == "install-reviewed" {
                "Plugin installed but inactive. Refresh to review installed versions."
            } else if result["action"] == "enable" {
                "Plugin enabled. Refresh to see installed versions."
            } else {
                "Plugin disabled and chat pins cleared. Refresh to see installed versions."
            };
            self.reset(notice);
        } else if (p.operation == "review" && result["schema"] == SCHEMA
            || p.operation == "sources" && result["schema"] == sources::SCHEMA)
            && let Some(review) = Review::parse(result, p.started, now)
        {
            self.reset("");
            self.inventory = Some(review);
        } else {
            self.reset(UNAVAILABLE);
        }
    }

    fn choose(&mut self, index: usize, action: Action, now: Instant) {
        self.expire(now);
        if self.selection.is_none()
            && self
                .inventory
                .as_ref()
                .and_then(|r| r.rows.get(index))
                .is_some_and(|v| action.offered(v))
        {
            self.selection = Some((index, action));
            self.serial = self.serial.wrapping_add(1);
        }
    }

    fn decide(&mut self, approved: bool, now: Instant) -> Option<Value> {
        self.expire(now);
        let (index, action) = self.selection?;
        let review = self.inventory.as_ref()?;
        let item = review.rows.get(index).filter(|row| action.offered(row))?;
        let id = Uuid::new_v4().to_string();
        let (operation, cmd, receipt) = if action == Action::Install {
            (
                "install-reviewed",
                json!({"type":"extension-v2:install-reviewed","chat_id":self.viewer,"request_id":id,
              "review_id":review.id,"item":item,"approved":approved}),
                json!({"schema":sources::SCHEMA,"review_id":review.id,"item":item,"changed":approved,"activated":false}),
            )
        } else {
            (
                "confirm",
                json!({"type":"extension-v2:confirm","chat_id":self.viewer,"request_id":id,
            "review_id":review.id,"item":item,"action":action.name(),"approved":approved}),
                json!({"schema":SCHEMA,"review_id":review.id,"item":item,"action":action.name(),"changed":approved}),
            )
        };
        self.reset("");
        self.pending = Some(Pending {
            operation,
            id,
            started: now,
            receipt: Some(receipt),
        });
        Some(cmd)
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        manager: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        self.expire(now);
        if self.inventory.is_some() || self.queue.is_some() || self.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(400));
        }
        if let Some(review) = &self.queue
            && let Some(index) = review.chosen
        {
            return review
                .decision(ui, index, now)
                .and_then(|approved| self.cancel_queued(approved, now));
        }
        if let Some((index, action)) = self.selection
            && let Some(review) = &self.inventory
        {
            let item = &review.rows[index];
            return decision(
                ui,
                manager,
                item,
                action,
                review.deadline.duration_since(now),
            )
            .and_then(|approved| self.decide(approved, now));
        }
        let mut command = None;
        let sources = self.inventory.as_ref().is_some_and(|r| r.sources.is_some());
        forms::section(
            ui,
            if self.queue.is_some() {
                "Queued plugin requests"
            } else if sources {
                "Plugin folder"
            } else if !self.installed {
                "Plugin requests"
            } else {
                "Installed plugins"
            },
        );
        ui.horizontal_wrapped(|ui| {
            if self.installed {
                let button = ui.add_enabled(
                    self.pending.is_none(),
                    Button::new(if sources || self.queue.is_some() {
                        "Refresh installed"
                    } else {
                        "Refresh"
                    }),
                );
                manager.watch("Refresh plugins", &button);
                if button.clicked() {
                    command = self.refresh(now);
                }
            }
            if self.inventory.as_ref().is_some_and(|r| r.inspect) {
                let button = ui.button("Inspect folder");
                manager.watch("Inspect folder", &button);
                if button.clicked() {
                    command = self.inspect(now);
                }
            }
            if self.queue_available
                && ui
                    .add_enabled(
                        self.pending.is_none(),
                        Button::new("Review queued requests…"),
                    )
                    .clicked()
            {
                command = self.read_queue(now);
            }
        });
        if self.pending.is_some() {
            ui.weak("Waiting for the host…");
        }
        if !self.notice.is_empty() {
            ui.label(self.notice);
        }
        if let Some(review) = &self.queue
            && let Some(index) = review.list(ui)
        {
            self.choose_queued(index, now);
        }
        if let Some(review) = &self.inventory {
            if !review.rows.is_empty() || !self.filter.is_empty() {
                ui.add(
                    TextEdit::singleline(&mut self.filter)
                        .id_salt("plugin filter")
                        .hint_text("Filter by plugin, version, kind or folder")
                        .char_limit(96)
                        .desired_width(f32::INFINITY),
                );
            }
            let query = self.filter.trim().to_ascii_lowercase();
            if let Some(stats) = &review.sources {
                if let Some(index) = stats.draw(ui, manager, &review.rows, &query) {
                    self.choose(index, Action::Install, now);
                }
                return command;
            }
            if review.inspect {
                ui.weak("Inspect folder checks config/plugins for local packages. Nothing is installed during inspection.");
            }
            if review.rows.is_empty() {
                ui.weak("No plugins installed in this profile.");
            } else {
                ui.weak("Latest installed version of each plugin. Review a change to compare exact versions and digests.");
            }
            let mut chosen = None;
            let mut found = false;
            for (i, row) in review.rows.iter().enumerate() {
                if !matches_filter(row, &query) {
                    continue;
                }
                found = true;
                ui.add_space(5.);
                ui.label(
                    RichText::new(string(&row["package_id"]))
                        .monospace()
                        .size(14.)
                        .color(PAPER),
                );
                ui.label(description(row));
                ui.horizontal_wrapped(|ui| {
                    for action in [Action::Enable, Action::Disable] {
                        if action.offered(row) {
                            let label = match action {
                                Action::Enable if row["active_digest"] != "" => "Review switch…",
                                Action::Enable => "Review enable…",
                                Action::Disable => "Review disable…",
                                Action::Install => continue,
                            };
                            let button = ui.button(label);
                            if i == 0 {
                                manager.watch(label, &button);
                            }
                            if button.clicked() {
                                chosen = Some((i, action));
                            }
                        }
                    }
                });
                ui.separator();
            }
            if !found && !review.rows.is_empty() {
                ui.weak("No matching installed plugins.");
            }
            if let Some((index, action)) = chosen {
                self.choose(index, action, now);
            }
        }
        command
    }
}

fn matches_filter(row: &Value, query: &str) -> bool {
    query.is_empty()
        || ["package_id", "version", "folder"].iter().any(|key| {
            row[*key]
                .as_str()
                .is_some_and(|s| s.to_ascii_lowercase().contains(query))
        })
        || row["kinds"].as_array().is_some_and(|kinds| {
            kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|s| s.to_ascii_lowercase().contains(query))
        })
}

fn description(row: &Value) -> String {
    let version = string(&row["version"]);
    let active = string(&row["active_version"]);
    let status = if active.is_empty() {
        "Inactive".into()
    } else {
        format!("Active {active}")
    };
    format!(
        "Installed {version}   ·   {status}   ·   {} chat pins   ·   {} developer mounts",
        row["pins"], row["dev_mounts"]
    )
}

fn decision(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    row: &Value,
    action: Action,
    left: Duration,
) -> Option<bool> {
    let (title, confirm) = match action {
        Action::Enable if row["active_digest"] != "" => {
            ("Switch active version?", "Switch version")
        }
        Action::Enable => ("Enable plugin for this profile?", "Enable plugin"),
        Action::Disable => ("Disable plugin for this profile?", "Disable and clear pins"),
        Action::Install => ("Install this plugin disabled?", "Install disabled"),
    };
    forms::subheading(ui, title);
    ui.separator();
    ui.monospace(string(&row["package_id"]));
    if action == Action::Install {
        sources::describe(ui, row);
    } else {
        ui.label(description(row));
    }
    let kinds = row["kinds"]
        .as_array()?
        .iter()
        .map(string)
        .collect::<Vec<_>>();
    if !kinds.is_empty() {
        ui.weak(kinds.join(", "));
    }
    for (title, field) in [
        (
            if action == Action::Install {
                "Source SHA-256"
            } else {
                "Installed SHA-256"
            },
            "package_digest",
        ),
        ("Active SHA-256", "active_digest"),
    ] {
        if row[field] != "" {
            ui.weak(title);
            ui.monospace(string(&row[field]));
        }
    }
    ui.separator();
    match action {
        Action::Install=>ui.label("This copies a local package into this profile. It stays disabled. No dependencies are installed and any active version stays unchanged. Review activation separately."),
        Action::Enable=>ui.label("Plugins can run local code when used. Enable only a version you trust. Existing chat pins stay in place."),
        Action::Disable=>ui.label("This disables the active version and clears every chat pin for this plugin across the profile. Installed files stay in place."),
    };
    ui.weak("Developer mounts are unaffected. This change does not launch plugin code.");
    ui.weak(format!(
        "Review expires in {} s",
        left.as_millis().div_ceil(1000)
    ));
    ui.horizontal_wrapped(|ui| {
        let back = ui.button("Back");
        manager.watch("Back from plugin review", &back);
        let approve = ui.button(confirm);
        manager.watch(confirm, &approve);
        if back.clicked() {
            Some(false)
        } else if approve.clicked() {
            Some(true)
        } else {
            None
        }
    })
    .inner
}
