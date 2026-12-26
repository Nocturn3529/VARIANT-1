use super::*;
use crate::tool_catalog::{Change, Repair, available};
use std::time::Instant;

impl Change {
    fn label(self, repair: Option<Repair>) -> &'static str {
        match self {
            Self::Release => "Close Python",
            Self::Reset => "Reset tools",
            Self::Rebase if repair.is_some() => "Repair catalog",
            Self::Rebase => "Update catalog",
        }
    }
}

impl Desktop {
    pub(super) fn tick_tools(&mut self, ctx: &Context) {
        let visible = self.showing_control(turns::Control::Tools)
            && self.deck.supports_turn_controls()
            && !self.settings.open
            && !self.tasks.open
            && !self.menu
            && self.deck.library.edit.is_none()
            && self.reviews.pending.is_none();
        for cmd in self.tools.update(&mut self.deck, visible, Instant::now()) {
            self.post(Some(cmd));
        }
        if self.tools.waiting() || self.tools.confirming() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(super) fn tools_panel(&mut self, ui: &mut Ui) {
        let ready = self.tools.active(&self.deck) && available(&self.deck);
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            let hit = ui.add_enabled(
                self.tools.active(&self.deck) && self.deck.ready() && !self.tools.waiting(),
                Button::new("Refresh").small(),
            );
            self.manager.watch("Refresh tools", &hit);
            refresh = hit.clicked();
        });
        if refresh {
            if ready {
                self.load_tools(false);
            }
            if !ready
                || self
                    .deck
                    .current()
                    .is_some_and(|c| !c.controls.items.is_empty())
            {
                for cmd in self.deck.refresh_control_state() {
                    self.post(Some(cmd));
                }
            }
            return;
        }
        if !ready {
            ui.weak("Wait for this chat and any active goal to finish. Only messages on hold can stay in the queue during a catalog update or repair.");
            return;
        }
        if self.trial_profile
            && self
                .deck
                .current()
                .is_some_and(|c| !c.controls.items.is_empty())
        {
            ui.weak("Updating tools with messages on hold requires the main window of a regular profile.");
            return;
        }
        if !self.tools.note.is_empty() {
            ui.label(self.tools.note);
        }
        if self.tools.waiting() {
            ui.weak(if self.tools.writing() {
                "Waiting for confirmation…"
            } else {
                "Checking this chat’s tools…"
            });
            return;
        }
        let Some(snapshot) = self.tools.snapshot.as_ref() else {
            return;
        };
        let c = &snapshot.catalog;
        ui.weak(format!(
            "{} of {} enabled · Revision {}",
            c.enabled, c.total, c.revision
        ));
        ui.add_space(5.);
        ui.label(format!(
            "Category  {}",
            c.category.as_deref().unwrap_or("None selected")
        ));
        ui.label(snapshot.kernel_label());
        if c.rebase {
            ui.colored_label(
                Color32::LIGHT_YELLOW,
                match c.repair {
                    Some(Repair::Mutation)=>"The saved custom tools failed verification. Repair this chat’s catalog to use tools again.",
                    Some(Repair::Legacy)=>"The older Python catalog changed. Repair this chat’s catalog to use tools again.",
                    None=>"This chat needs a catalog update before its tools can run.",
                },
            );
        }
        let parked = snapshot.parked_count();
        if parked > 0 {
            ui.separator();
            ui.strong(if parked == 1 {
                "1 message on hold".to_string()
            } else {
                format!("{parked} messages on hold")
            });
            ui.label(
                "Messages stay in the queue. To send one, choose Continue in the message queue.",
            );
            if !self.tools.confirming() && ui.button("Back to message queue").clicked() {
                self.open_control(turns::Control::Queue);
                return;
            }
        }
        if self.tools.confirming() {
            let Some(action) = snapshot.action() else {
                return;
            };
            ui.separator();
            let label = action.label(c.repair);
            ui.strong(format!("{label} for this chat?"));
            match action {
                Change::Release => {
                    ui.label("The Python process will stop. Variables and unsaved work in memory may be lost.");
                    ui.weak("Closing Python leaves tool settings unchanged.");
                }
                Change::Reset => {
                    ui.label("Keep this release and clear the selected category. Previous grants and saved shortcuts will stop working.");
                    ui.label(if c.reset_slots {
                        "Active tools return to their original versions or empty slots."
                    } else {
                        "Mutation is off or frozen. Activated tools stay in place."
                    });
                    ui.weak(if snapshot.live_reset() {
                        "Python keeps running. Drafts and version history are kept."
                    } else {
                        "Drafts and version history are kept."
                    });
                }
                Change::Rebase if c.repair.is_some() => {
                    ui.label(if c.release==c.current {
                        "Keep this release and clear the selected category, grants and saved tool references."
                    } else {
                        "Switch to the current release and clear the selected category, grants and saved tool references."
                    });
                    ui.label("This archives existing custom tool records and turns off Mutation writes for this chat. Previous custom tools will no longer be active.");
                }
                Change::Rebase => {
                    ui.label("Switch to the current release. This clears category history, grants and saved shortcuts.");
                    ui.label("This deletes custom tool drafts, versions, activations, trial and run history, and tool receipts in this chat, even when Mutation is frozen.");
                    ui.weak(if c.source == "legacy" {
                        "Your older Python catalog stays intact. Native authoring starts off."
                    } else {
                        "Your Mutation preference stays the same."
                    });
                }
            }
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button("Cancel");
                self.manager.watch("Cancel tool change", &cancel);
                let ok = ui.button(RichText::new(label).color(Color32::LIGHT_RED));
                self.manager.watch(label, &ok);
                if cancel.clicked() {
                    self.tools.cancel();
                } else if ok.clicked() {
                    let cmd = self.tools.confirm(&self.deck, Instant::now());
                    self.post(cmd);
                }
            });
            return;
        }
        ui.add_space(4.);
        if let Some(action) = snapshot.action() {
            if action == Change::Release {
                ui.weak("Close Python before resetting or updating tools.");
            }
            let title = format!("{}…", action.label(c.repair));
            let response = ui.button(&title);
            self.manager.watch(&title, &response);
            if response.clicked() {
                self.load_tools(true);
                return;
            }
        } else if parked > 0 {
            ui.weak(if c.rebase {
                "This update needs a closed Python session."
            } else {
                "The catalog is current. Reset is available with an empty queue."
            });
        } else if c.source == "absent" {
            ui.weak("This chat hasn’t used a tool category yet.");
        } else {
            ui.weak("Refresh once Python is idle to check available changes.");
        }
        ui.add_space(6.);
        ui.separator();
        for (category, entries) in &c.groups {
            let count = entries.iter().filter(|(_, enabled)| *enabled).count();
            CollapsingHeader::new(format!("{category}   {count}/{}", entries.len()))
                .id_salt(category)
                .show(ui, |ui| {
                    for (name, enabled) in entries {
                        if *enabled {
                            ui.label(name);
                        } else {
                            ui.weak(format!("{name} · Unavailable"));
                        }
                    }
                });
        }
        ui.add_space(5.);
        ui.collapsing("Release details", |ui| {
            ui.weak("Saved release");
            ui.add(
                Label::new(
                    RichText::new(if c.release.is_empty() {
                        "Unversioned"
                    } else {
                        &c.release
                    })
                    .monospace()
                    .small(),
                )
                .wrap(),
            );
            if c.current != c.release {
                ui.weak("Current release");
                ui.add(Label::new(RichText::new(&c.current).monospace().small()).wrap());
            }
        });
    }

    fn load_tools(&mut self, review: bool) {
        for cmd in self.tools.load(&self.deck, review, Instant::now()) {
            self.post(Some(cmd))
        }
    }
}
