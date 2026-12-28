use super::*;
use std::time::Instant;

#[cfg(target_os = "macos")]
mod mac;
mod system;
mod usage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Tab {
    #[default]
    Inference,
    System,
    Cloud,
    Models,
}

const TABS: [(Tab, &str, &str); 4] = [
    (Tab::Inference, "Inference", "inference:telemetry"),
    (Tab::System, "System", "hardware:telemetry"),
    (Tab::Cloud, "Cloud", "cloud:usage"),
    (Tab::Models, "Models", "model:usage"),
];

#[derive(Default)]
struct Reading {
    latest: Option<Value>,
    at: Option<Instant>,
    clock: String,
}

#[derive(Default)]
pub(super) struct Overview {
    tab: Tab,
    epoch: u64,
    streams: [Reading; 4],
    charts: system::History,
    hardware_due: Option<Instant>,
    usage_due: Option<Instant>,
    #[cfg(target_os = "macos")]
    disk: Option<disk::Worker>,
}

#[cfg(target_os = "macos")]
mod disk {
    use super::*;
    use std::sync::mpsc::{self, Receiver, SyncSender};

    pub(super) struct Worker {
        sample: SyncSender<()>,
        values: Receiver<(Instant, Option<mac::Disk>)>,
    }

    impl Worker {
        pub(super) fn start(ctx: &Context) -> Option<Self> {
            let (sample, rx) = mpsc::sync_channel(1);
            let (tx, values) = mpsc::sync_channel(1);
            let wake = ctx.clone();
            std::thread::Builder::new()
                .name("overview-disk".into())
                .spawn(move || {
                    let mut sampler = mac::Sampler::default();
                    while rx.recv().is_ok() {
                        let value = sampler.sample();
                        if tx.send((Instant::now(), value)).is_err() {
                            break;
                        }
                        wake.request_repaint_of(ViewportId::ROOT);
                    }
                })
                .ok()?;
            Some(Self { sample, values })
        }
        pub(super) fn update(&self, history: &mut system::History, due: bool) {
            if let Ok((time, value)) = self.values.try_recv() {
                history.disk(time, value);
            }
            if due {
                let _ = self.sample.try_send(());
            }
        }
    }
}

impl Overview {
    fn bind(&mut self, epoch: u64) {
        if self.epoch != epoch {
            *self = Self {
                epoch,
                tab: self.tab,
                ..Default::default()
            };
        }
    }

    fn requests(&mut self, now: Instant) -> Vec<Value> {
        let mut messages = Vec::new();
        if self.epoch == 0 {
            return messages;
        }
        if self.hardware_due.is_none_or(|at| at <= now) {
            messages.push(serde_json::json!({"type":"hardware:telemetry"}));
            self.hardware_due = Some(now + Duration::from_secs(1));
        }
        if self.usage_due.is_none_or(|at| at <= now) {
            for (tab, _, kind) in TABS {
                if tab != Tab::System {
                    messages.push(serde_json::json!({"type":kind}));
                }
            }
            self.usage_due = Some(now + Duration::from_secs(5));
        }
        messages
    }

    pub(super) fn tick(&mut self, ctx: &Context, active: bool, epoch: u64) -> Vec<Value> {
        self.bind(if active { epoch } else { 0 });
        if !active || epoch == 0 {
            return Vec::new();
        }
        let now = Instant::now();
        let commands = self.requests(now);
        #[cfg(target_os = "macos")]
        {
            if self.disk.is_none() {
                self.disk = disk::Worker::start(ctx);
            }
            if let Some(worker) = &self.disk {
                worker.update(
                    &mut self.charts,
                    commands
                        .first()
                        .is_some_and(|v| v["type"] == "hardware:telemetry"),
                );
            }
        }
        ctx.request_repaint_after(
            self.hardware_due
                .unwrap_or(now)
                .saturating_duration_since(now),
        );
        commands
    }

    pub(super) fn receive(&mut self, frame: &Value, epoch: u64) -> bool {
        let Some((tab, _, _)) = TABS.iter().find(|t| frame["type"] == t.2) else {
            return false;
        };
        if self.epoch != epoch || epoch == 0 || frame.get("error").is_some() {
            return true;
        }
        let now = Instant::now();
        let data = if *tab == Tab::System {
            self.charts.record(now, frame);
            None
        } else {
            Some(frame.clone())
        };
        self.streams[*tab as usize] = Reading {
            latest: data,
            at: Some(now),
            clock: chrono::Local::now().format("%H:%M:%S").to_string(),
        };
        true
    }

    fn live(&self) -> bool {
        self.live_tab(self.tab)
    }

    fn live_tab(&self, tab: Tab) -> bool {
        self.epoch > 0
            && self.streams[tab as usize].at.is_some_and(|at| {
                at.elapsed() < Duration::from_millis(if tab == Tab::System { 3500 } else { 12000 })
            })
    }

    // The picker can borrow an existing reading. Opening it never starts a poll.
    pub(super) fn model_usage(&self, epoch: u64) -> Option<&Value> {
        if self.epoch != epoch || !self.live_tab(Tab::Models) {
            return None;
        }
        self.streams[Tab::Models as usize]
            .latest
            .as_ref()?
            .get("model_usage")
    }

    pub(super) fn show(&mut self, ui: &mut Ui, manager: &mut sidebar::Manager) {
        let rect = ui.max_rect();
        let tabs = Rect::from_min_size(rect.min, vec2(rect.width(), 37.));
        let p = ui.painter().clone();
        p.hline(tabs.x_range(), tabs.bottom() - 0.5, (1., EDGE));
        let mut x = tabs.left() + 12.;
        for (tab, title, _) in TABS {
            let font = FontId::proportional(12.);
            let width = p
                .layout_no_wrap(title.to_owned(), font.clone(), PAPER)
                .size()
                .x
                + 18.;
            let block = Rect::from_min_size(pos2(x, tabs.top() + 5.), vec2(width, 26.));
            let hit = ui
                .interact(block, ui.scope_id().with(("overview", tab)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            manager.watch(&format!("Overview {title}"), &hit);
            hit.widget_info(|| {
                WidgetInfo::selected(Role::Tab, hit.enabled(), self.tab == tab, title)
            });
            if hit.clicked() {
                self.tab = tab;
                ui.ctx().request_repaint();
            }
            let highlight = self.tab == tab || hit.hovered() || hit.has_focus();
            if highlight {
                p.rect_filled(block, 0., RAISED);
            }
            p.text(
                block.center(),
                Align2::CENTER_CENTER,
                title,
                font,
                if highlight { PAPER } else { MUTED },
            );
            x += width + 3.;
        }
        let active = &self.streams[self.tab as usize];
        let live = self.live();
        let mut status = match (self.epoch, active.at, live) {
            (0, _, _) => "Offline".to_owned(),
            (_, None, _) => "Waiting for data".to_owned(),
            (_, _, true) => format!("Updated · {}", active.clock),
            _ => format!("Last update · {}", active.clock),
        };
        let free = tabs.right() - x;
        if free < 156. && active.at.is_some() {
            status = if live {
                active.clock.clone()
            } else {
                "Last known".into()
            };
        }
        if free > 80. {
            let tint = if live {
                Color32::from_rgb(161, 197, 148)
            } else {
                MUTED
            };
            let font = FontId::monospace(10.5);
            let size = p
                .layout_no_wrap(status.clone(), font.clone(), tint)
                .size()
                .x;
            if size + 24. <= free {
                let end = tabs.right_center() - vec2(14., 0.);
                p.text(end, Align2::RIGHT_CENTER, status, font, tint);
                if live {
                    p.circle_filled(end - vec2(size + 8., 0.), 2.4, GREEN);
                }
            }
        }
        let body = Rect::from_min_max(
            tabs.left_bottom() + vec2(14., 10.),
            rect.max - vec2(14., 10.),
        );
        let mut area = sub(ui, body, ("overview contents", self.epoch, self.tab));
        let now = Instant::now();
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut area, |ui| match self.tab {
                Tab::System => self.charts.show(ui, body.height(), live, now),
                Tab::Inference => {
                    if usage::inference(ui, active.latest.as_ref(), live) {
                        self.usage_due = None;
                        ui.ctx().request_repaint_of(ViewportId::ROOT);
                    }
                }
                Tab::Cloud => usage::cloud(ui, active.latest.as_ref(), live),
                Tab::Models => usage::models(ui, active.latest.as_ref(), live),
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn narrow_and_wide_overviews_fit_the_window_without_starting_a_worker() {
        let now = Instant::now();
        for width in [410., 440., 720., 960.] {
            let ctx = Context::default();
            desktop_style(&ctx);
            let mut overview = Overview::default();
            overview.bind(4);
            overview.charts.record(
                now,
                &serde_json::json!({
                    "cpu":{"utilization_pct":22.}, "memory":{"total_mb":8192,"variant1_used_mb":46},
                    "gpus":[{"index":0,"name":"GPU","utilization_pct":60.}]
                }),
            );
            let mut manager = sidebar::Manager::default();
            for (tab, _, _) in TABS {
                overview.tab = tab;
                let mut out = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 395.))),
                        ..Default::default()
                    },
                    |ui| {
                        overview.show(ui, &mut manager);
                        assert!(ui.min_rect().right() <= width + 1.);
                    },
                );
                out.textures_delta.clear();
                assert!(out.platform_output.commands.is_empty());
            }
            #[cfg(target_os = "macos")]
            assert!(overview.disk.is_none());
        }
    }

    #[test]
    fn model_details_may_borrow_only_a_fresh_reading_for_the_same_connection() {
        let mut state = Overview::default();
        state.bind(3);
        let frame =
            serde_json::json!({"type":"model:usage","model_usage":{"models":[],"totals":{}}});
        assert!(state.model_usage(3).is_none());
        assert!(state.receive(&frame, 3));
        assert_eq!(state.model_usage(3), Some(&frame["model_usage"]));
        assert!(state.model_usage(4).is_none());
        state.streams[Tab::Models as usize].at = Some(Instant::now() - Duration::from_secs(13));
        assert!(state.model_usage(3).is_none());
        assert!(state.receive(&frame, 3));
        state.bind(0);
        assert!(state.model_usage(3).is_none() && state.model_usage(0).is_none());
    }

    #[test]
    fn reads_are_bounded_to_visible_owner_and_expire_on_epoch_changes() {
        let mut state = Overview::default();
        let now = Instant::now();
        assert!(state.requests(now).is_empty());
        state.bind(3);
        let reads = state.requests(now);
        assert_eq!(reads.len(), 4);
        assert!(reads.iter().all(|v| v.as_object().unwrap().len() == 1));
        assert!(state.requests(now + Duration::from_millis(999)).is_empty());
        assert_eq!(
            state.requests(now + Duration::from_secs(1))[0]["type"],
            "hardware:telemetry"
        );
        assert_eq!(state.requests(now + Duration::from_secs(5)).len(), 4);
        let frame = serde_json::json!({"type":"inference:telemetry"});
        assert!(state.receive(&frame, 2));
        assert!(!state.live());
        assert!(state.receive(&frame, 3));
        assert!(state.live());
        state.tab = Tab::Cloud;
        assert!(!state.live());
        state.bind(4);
        state.tab = Tab::Inference;
        assert!(!state.live());
        assert!(state.streams.iter().all(|v| v.at.is_none()));
        state.bind(0);
        assert!(state.requests(now + Duration::from_secs(30)).is_empty());
    }
}
