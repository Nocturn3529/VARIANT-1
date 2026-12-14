use super::*;
mod control;
use crate::continuity::recent::{Cell, Recent, State};
use std::time::{SystemTime, UNIX_EPOCH};

fn age(stamp: f64) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if stamp == 0. || stamp as u64 > seconds {
        return "Time unavailable".into();
    }
    match seconds - stamp as u64 {
        0..60 => "Just now".into(),
        n @ 60..3600 => format!("{} min ago", n / 60),
        n @ 3600..86400 => format!("{} h ago", n / 3600),
        n => format!("{} d ago", n / 86400),
    }
}

fn row(ui: &mut Ui, cell: &Cell) {
    let duration = match cell.duration_ms {
        Some(ms) if ms < 1000. => format!("{ms:.0} ms"),
        Some(ms) => format!("{:.2} s", ms / 1000.),
        None => "Duration unknown".into(),
    };
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.monospace(format!("#{}", cell.sequence));
        ui.strong(cell.status);
        ui.weak(age(cell.completed_at));
    });
    ui.add(
        Label::new(
            RichText::new(format!(
                "Generation {}  ·  In [{}]  ·  {duration}",
                cell.generation, cell.execution
            ))
            .small()
            .color(MUTED),
        )
        .wrap(),
    );
}

impl Desktop {
    pub(in crate::ui) fn drop_recent(&mut self) {
        if let Some(panel) = self.recent.take() {
            panel.abandon(&mut self.deck);
        }
    }

    pub(super) fn recent_available(&self) -> bool {
        !self.pinned
            && !self.trial_profile
            && self.config.runtime == Runtime::Native
            && !self.windows.contains(&self.deck.active)
            && !self.continuity.writing()
            && !self.continuity.release_waiting()
            && self.continuity.release_preview().is_none()
            && self.continuity.preview().is_none()
            && self.continuity.reviewing().is_none()
            && Recent::available(&self.deck)
    }

    pub(super) fn request_recent(&mut self) {
        if self.recent_available()
            && let Some((panel, cmd)) = Recent::open(&self.deck, Instant::now())
        {
            self.recent = Some(panel);
            self.post(Some(cmd));
        }
    }

    pub(super) fn tick_recent(&mut self, ctx: &Context, visible: bool) {
        let Some(panel) = &mut self.recent else {
            return;
        };
        let now = Instant::now();
        if !visible
            || self.pinned
            || self.windows.contains(&self.deck.active)
            || !panel.valid(&self.deck)
        {
            self.drop_recent();
        } else if panel.tick(now) || panel.tick_control(&self.deck, now) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(super) fn recent_panel(&mut self, ui: &mut Ui) -> bool {
        if self.recent_control(ui) {
            return true;
        }
        let Some(panel) = self.recent.as_ref().filter(|p| p.valid(&self.deck)) else {
            return false;
        };
        let mut close = false;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.heading("Recent cells");
            refresh = ui
                .add_enabled(
                    !matches!(panel.state, State::Waiting(_)),
                    Button::new("Refresh").small(),
                )
                .clicked();
            close = ui.small_button("Back").clicked();
        });
        if close {
            self.recent = None;
            return true;
        }
        if refresh {
            self.request_recent();
            return true;
        }
        match &panel.state {
            State::Control(_) => return true,
            State::Waiting(_) => {
                ui.weak("Checking Python history…");
            }
            State::Notice(message) => {
                ui.label(*message);
            }
            State::Ready(report) => {
                if let Some(target) = &report.target {
                    let title = if target.interrupt() {
                        "Review interrupt…"
                    } else {
                        "Review restart…"
                    };
                    let button = ui.add(Button::new(title).small().corner_radius(3.));
                    self.manager.watch(title, &button);
                    if button.clicked() {
                        let cmd = self
                            .recent
                            .as_mut()
                            .and_then(|panel| panel.review(&self.deck, Instant::now()));
                        self.post(cmd);
                        return true;
                    }
                }
                if report.cells.is_empty() {
                    ui.weak("No completed Python cells recorded for this chat.");
                } else {
                    ui.weak("Up to 20 recorded cells in this chat, newest first.");
                }
                for cell in report.cells.iter().rev() {
                    row(ui, cell);
                }
            }
        }
        true
    }
}
