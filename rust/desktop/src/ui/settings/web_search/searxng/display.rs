use super::*;

fn value(ui: &mut Ui, name: &str, text: &str) {
    ui.weak(name);
    ui.add(
        Label::new(RichText::new(text).monospace().size(12.))
            .selectable(true)
            .wrap(),
    );
}

fn details(ui: &mut Ui, status: &Status) {
    if status.local() {
        value(ui, "Local address", &status.base_url);
    } else {
        ui.label("Only a local HTTP address on 127.0.0.1 or [::1] supports service controls.");
    }
    ui.horizontal_wrapped(|ui| {
        ui.weak("Last known state");
        ui.strong(if status.ready {
            "Ready"
        } else {
            "Readiness unconfirmed"
        });
        if status.running {
            ui.label(if status.owned {
                "App container running"
            } else {
                "Running"
            });
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(if status.managed {
            "Managed"
        } else {
            "User managed"
        });
        if status.managed {
            ui.weak(if status.autostart {
                "Automatic startup on"
            } else {
                "Automatic startup off"
            });
        }
    });
    if status.managed || status.owned {
        ui.horizontal_wrapped(|ui| {
            ui.weak("Runtime");
            ui.monospace(match status.runtime.as_str() {
                "docker" => "Docker",
                "podman" => "Podman",
                _ => "Unavailable",
            });
        });
        value(ui, "Container", &status.container_name);
        value(ui, "Image", &status.docker_image);
    }
}

impl Action {
    fn prompt(self, ui: &mut Ui) -> Option<bool> {
        let button = match self {
            Self::Check => {
                forms::subheading(ui, "Check the local service?");
                ui.label("Read /config at the address above and inspect the saved container if present. No search query will be sent.");
                "Check service"
            }
            Self::Start => {
                forms::subheading(ui, "Start the local service?");
                ui.label("VARIANT-1 may write private SearXNG settings, start its container or run the local image, then read /config. It won’t pull an image.");
                ui.label("When used, the running service may contact search providers.");
                "Start service"
            }
            Self::Stop => {
                forms::subheading(ui, "Stop this app’s container?");
                ui.label("This can interrupt searches across chats. The automatic startup preference stays unchanged.");
                "Stop service"
            }
        };
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Cancel").clicked() {
                Some(false)
            } else if ui.button(button).clicked() {
                Some(true)
            } else {
                None
            }
        })
        .inner
    }
}

impl Panel {
    pub(in crate::ui::settings::web_search) fn show_service(
        &mut self,
        ui: &mut Ui,
        now: Instant,
    ) -> Option<Value> {
        let service = self.service.as_mut()?;
        service.tick(now);
        forms::subheading(ui, "SearXNG status");
        if let Some(p) = &service.pending {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            ui.weak(match p.request {
                Request::Snapshot => "Reading cached status…",
                Request::Review(_) => "Preparing review…",
                Request::Decision(_, false) => "Cancelling review…",
                Request::Decision(_, true) => {
                    "Waiting for the service response. This can take a few minutes."
                }
            });
            return None;
        }
        if let Some(review) = &service.review {
            let left = review.expires.saturating_duration_since(now);
            ui.ctx()
                .request_repaint_after(left.min(Duration::from_secs(1)));
            ui.weak(format!(
                "Review expires in {} s",
                left.as_millis().div_ceil(1000)
            ));
            ui.separator();
            details(ui, service.status.as_ref()?);
            ui.separator();
            let approved = review.action.prompt(ui)?;
            self.serial += 1;
            return service.decide(approved, now);
        }
        let mut back = false;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            back = ui.button("Back to providers").clicked();
            refresh = ui.button("Refresh cached status").clicked();
        });
        if back {
            self.invalidate(RETURN);
            return None;
        }
        if refresh {
            self.serial += 1;
            return service.snapshot(now);
        }
        if let Some(note) = service.notice {
            ui.label(note);
        }
        let status = service.status.as_ref()?;
        ui.separator();
        details(ui, status);
        ui.separator();
        ui.weak("Refreshing reads cached information. It won’t contact SearXNG or change the selected provider.");
        if service.notice.is_some() {
            return None;
        }
        let selection = ui
            .horizontal_wrapped(|ui| {
                for (action, label) in [
                    (Action::Check, "Review check…"),
                    (Action::Start, "Review start…"),
                    (Action::Stop, "Review stop…"),
                ] {
                    if status.permits(action) && ui.button(label).clicked() {
                        return Some(action);
                    }
                }
                if status.allowed_actions.is_empty() {
                    ui.weak("No service actions are available.");
                }
                None
            })
            .inner?;
        self.serial += 1;
        service.inspect(selection, now)
    }
}
