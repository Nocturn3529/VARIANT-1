use super::*;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Session {
    owner: String,
    epoch: u64,
    pub(super) popup: Option<Rect>,
    request: Option<String>,
    last: Option<Instant>,
    observed: Option<Instant>,
    rows: Vec<Row>,
}

#[derive(Debug)]
struct Row {
    owner: String,
    generation: u64,
    state: &'static str,
    cell: Option<String>,
    queued: u64,
    pid: Option<u64>,
    rss: Option<u64>,
    memory: std::collections::VecDeque<u64>,
    age: Option<u64>,
    idle: Option<u64>,
    last: Option<&'static str>,
}

fn seconds(v: &Value) -> Option<u64> {
    v.as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
        .map(|v| v as u64)
}

fn elapsed(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

impl Row {
    fn parse(row: &Value) -> Option<Self> {
        let owner = row["chat_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)?
            .to_owned();
        let generation = row["generation"].as_u64().filter(|n| *n > 0)?;
        let current = &row["current_cell"];
        let cell = current.is_object().then(|| {
            current["label"]
                .as_str()
                .unwrap_or("Cell running")
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect()
        });
        let state = if cell.is_some() {
            "Running"
        } else if row["busy"] == true {
            "Busy"
        } else {
            match row["state"].as_str()? {
                "ready" => "Ready",
                "idle" => "Idle",
                "running" | "busy" => "Running",
                "starting" => "Starting",
                "stopping" => "Stopping",
                "interrupted" => "Interrupted",
                _ => "Unknown",
            }
        };
        let last = match row["last_cell"]["status"].as_str() {
            Some("ok" | "done" | "completed" | "success") => Some("Completed"),
            Some("error" | "failed") => Some("Failed"),
            Some("cancelled" | "interrupted") => Some("Interrupted"),
            _ => None,
        };
        Some(Self {
            owner,
            generation,
            state,
            cell,
            last,
            queued: row["queued_cells"].as_u64().unwrap_or(0),
            pid: row["resources"]["process"]["pid"]
                .as_u64()
                .filter(|v| (2..=u32::MAX as u64).contains(v)),
            rss: row["resources"]["process"]["rss_bytes"].as_u64(),
            memory: Default::default(),
            age: seconds(&row["age_s"]),
            idle: seconds(&row["idle_s"]),
        })
    }
}

impl Session {
    pub(super) fn start(deck: &Deck) -> Self {
        Self {
            owner: deck.active.clone(),
            epoch: deck.epoch,
            ..Default::default()
        }
    }
    pub(super) fn current(&self, deck: &Deck) -> bool {
        !self.owner.is_empty()
            && self.owner == deck.active
            && deck.epoch == self.epoch
            && deck.switching.is_none()
    }
    pub(super) fn poll(&mut self, deck: &mut Deck, ctx: &Context) -> Option<Value> {
        if deck.epoch == 0 || !self.current(deck) {
            return None;
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        let next = if self.request.is_some() { 6 } else { 2 };
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(next))
        {
            return None;
        }
        let cmd = deck.inventory()?;
        self.last = Some(Instant::now());
        self.request = Some(cmd["request_id"].as_str()?.to_owned());
        Some(cmd)
    }
    pub(super) fn receive(&mut self, frame: &Value, deck: &Deck) {
        if frame["type"] != "kernel:inventory:result"
            || !self.current(deck)
            || self
                .request
                .as_ref()
                .is_none_or(|id| frame["request_id"] != *id)
        {
            return;
        }
        self.request = None;
        self.observed = None;
        let prior = std::mem::take(&mut self.rows);
        let Some(items) = frame["items"].as_array().filter(|v| v.len() <= 512) else {
            return;
        };
        if frame.get("ok").is_some_and(|v| v != true) || frame.get("error").is_some() {
            return;
        }
        let Some(mut rows) = items.iter().map(Row::parse).collect::<Option<Vec<_>>>() else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        if !rows.iter().all(|row| seen.insert(&row.owner)) {
            return;
        }
        rows.sort_by_key(|r| r.owner != self.owner);
        for row in &mut rows {
            if let (Some(_), Some(bytes)) = (row.pid, row.rss) {
                if let Some(old) = prior.iter().find(|old| {
                    old.owner == row.owner && old.generation == row.generation && old.pid == row.pid
                }) {
                    row.memory.clone_from(&old.memory);
                }
                row.memory.push_back(bytes);
                if row.memory.len() > 20 {
                    row.memory.pop_front();
                }
            }
        }
        self.rows = rows;
        self.observed = Some(Instant::now());
    }
    fn can_visit(&self, deck: &Deck, row: &Row) -> bool {
        self.current(deck)
            && self.fresh()
            && deck.ready()
            && row.owner != deck.active
            && deck
                .sessions
                .iter()
                .any(|s| s.id == row.owner && !s.archived)
            && row
                .pid
                .is_some_and(|pid| deck.workers.get(&row.owner) == Some(&(pid, row.generation)))
    }

    fn fresh(&self) -> bool {
        self.observed
            .is_some_and(|t| t.elapsed() < Duration::from_secs(6))
    }
    fn status(&self, deck: &Deck) -> (&'static str, Option<&Row>) {
        if !self.current(deck) {
            return ("No chat selected", None);
        }
        if deck.epoch == 0 {
            return ("Offline", None);
        }
        if !self.fresh() {
            return ("Awaiting status", None);
        }
        let Some(row) = self.rows.iter().find(|r| r.owner == deck.active) else {
            return ("No live kernel", None);
        };
        if deck
            .current()
            .and_then(|c| c.generation)
            .is_some_and(|n| n > row.generation)
        {
            return ("Awaiting status", None);
        }
        (row.state, Some(row))
    }
}

fn measured_cache(usage: &crate::context::Usage) -> Option<u64> {
    usage
        .latest
        .as_ref()
        .filter(|input| !usage.previous && usage.projection.is_none() && !input.estimated)?
        .cached
}

fn fact(ui: &mut Ui, title: &str, value: &str, tint: Color32) {
    let (rect, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 20.), Sense::hover());
    let w = rect.width() * 0.54;
    fit(
        ui.painter(),
        Rect::from_min_max(rect.min, rect.max - vec2(rect.width() - w, 0.)),
        title,
        11.5,
        SECONDARY,
    );
    let right = Rect::from_min_max(rect.min + vec2(w + 4., 0.), rect.max);
    let galley = ui
        .painter()
        .layout_no_wrap(value.to_owned(), FontId::proportional(11.5), tint);
    if galley.rect.width() > right.width() {
        fit(ui.painter(), right, value, 11.5, tint);
        hit.on_hover_text(value);
    } else {
        ui.painter().galley(
            right.right_center() - vec2(galley.rect.width(), galley.rect.height() / 2.),
            galley,
            tint,
        );
    }
}

impl Desktop {
    pub(super) fn cache_tokens(&self) -> Option<u64> {
        if !self.deck.ready() || self.windows.contains(&self.deck.active) {
            return None;
        }
        measured_cache(&self.deck.current()?.usage)
    }

    pub(super) fn runtime_popup(&mut self, ui: &Ui, hit: &Response, cached: Option<u64>) {
        let panel = &mut self.footer_ui.runtime;
        let mut open = panel.popup.is_some() && panel.current(&self.deck);
        if hit.clicked() {
            open = !open;
            if open {
                *panel = Session::start(&self.deck);
            }
            ui.ctx().request_repaint();
        }
        if !open || self.deck.switching.is_some() {
            panel.popup = None;
            return;
        }
        let (state, row) = if self.pinned {
            ("Main window", None)
        } else {
            panel.status(&self.deck)
        };
        let mut manage = false;
        let shown = Popup::from_response(hit)
            .align(RectAlign::TOP_END)
            .open_bool(&mut open)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .gap(6.)
            .frame(Frame::new().fill(PANEL).inner_margin(11).stroke((1., EDGE)))
            .show(|ui| {
                ui.set_width(264.);
                ui.spacing_mut().item_spacing.y = 2.;
                ui.label(RichText::new("Session runtime").font(semibold(13.)));
                ui.add(
                    Label::new(RichText::new(self.deck.title()).size(12.).color(MUTED)).truncate(),
                );
                ui.separator();
                let (heat, tint) = match cached {
                    Some(0) => ("Cold", Color32::from_rgb(145, 177, 221)),
                    Some(_) => ("Warm", Color32::from_rgb(137, 211, 170)),
                    None => ("Unreported", MUTED),
                };
                fact(ui, "Prompt cache", heat, tint);
                if let Some(n) = cached {
                    fact(ui, "Tokens reused", &token_count(n), PAPER);
                }
                ui.separator();
                fact(ui, "Python kernel", state, PAPER);
                if self.pinned
                    && let Some(n) = self.deck.current().and_then(|c| c.generation)
                {
                    fact(ui, "Last generation", &n.to_string(), PAPER);
                }
                if let Some(kernel) = row {
                    fact(ui, "Generation", &kernel.generation.to_string(), PAPER);
                    if let Some(cell) = &kernel.cell {
                        fact(ui, "Running cell", cell, PAPER);
                    }
                    if kernel.queued > 0 {
                        fact(ui, "Queued cells", &kernel.queued.to_string(), PAPER);
                    }
                }
                if self.pinned {
                    ui.weak("Manage kernels from the main window.");
                } else {
                    ui.add_space(5.);
                    let btn = ui.add_enabled(
                        self.deck.ready(),
                        Button::new("Manage kernels  ›").min_size(vec2(ui.available_width(), 27.)),
                    );
                    self.manager.watch("Manage kernels", &btn);
                    manage = btn.clicked();
                }
            });
        panel.popup = shown.filter(|_| open).map(|out| out.response.rect);
        if manage {
            self.footer_ui.open_kernels();
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn kernel_manager(&mut self, ui: &mut Ui) {
        let panel = &self.footer_ui.runtime;
        let mut visit = None;
        let can_navigate = !self.pinned
            && !self.quit_active()
            && !self.continuity.writing()
            && !self.continuity.release_waiting()
            && self.continuity.release_preview().is_none()
            && self.continuity.reviewing().is_none()
            && self.continuity.preview().is_none();
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Live Python sessions").font(semibold(13.)));
            ui.weak(if panel.fresh() {
                format!("{} live", panel.rows.len())
            } else {
                "Checking…".into()
            });
            refresh = ui.small_button("Refresh").clicked();
        });
        ui.add_space(4.);
        if !panel.fresh() {
            ui.weak(if self.deck.epoch == 0 {
                "Offline"
            } else if panel.request.is_none() && panel.last.is_some() {
                "Inventory unavailable."
            } else {
                "Waiting for kernel inventory…"
            });
        } else if panel.rows.is_empty() {
            ui.weak("No live kernels. A Python call starts a session when needed.");
        } else {
            for row in &panel.rows {
                let current = row.owner == self.deck.active;
                let name = self
                    .deck
                    .sessions
                    .iter()
                    .find(|s| s.id == row.owner)
                    .map_or("Python session", |s| s.title.as_str());
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(10)
                    .stroke((1., EDGE))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(name).font(semibold(13.)));
                            if current {
                                ui.label(RichText::new("This chat").size(11.).color(GREEN));
                            } else if ui.add_enabled(can_navigate && panel.can_visit(&self.deck,row), Button::new("Open chat").small())
                                .on_hover_text("Go to this chat. Review its current Python session there.")
                                .on_disabled_hover_text("Refresh the inventory and finish any pending review. The owning chat must be available.")
                                .clicked() {
                                visit = Some(row);
                            }
                            ui.weak(format!("Gen {}", row.generation));
                            ui.label(row.state);
                        });
                        ui.horizontal_wrapped(|ui| {
                            if let Some(cell) = &row.cell {
                                ui.label(cell);
                            } else if let Some(last) = row.last {
                                ui.weak(format!("Last cell · {last}"));
                            }
                            if row.queued > 0 {
                                ui.label(format!("{} queued", row.queued));
                            }
                            if let Some(bytes) = row.rss {
                                ui.weak(format!("{:.1} MiB interpreter", bytes as f64 / 1048576.));
                                if row.memory.len() > 1 {
                                    let peak = *row.memory.iter().max().unwrap_or(&bytes);
                                    let (area, hit) = ui.allocate_exact_size(vec2(68., 16.), Sense::hover());
                                    let points: Vec<_> = row.memory.iter().enumerate().map(|(i,rss)| {
                                        pos2(area.left() + area.width() * i as f32 / (row.memory.len()-1) as f32,
                                            area.bottom() - area.height() * *rss as f32 / peak.max(1) as f32)
                                    }).collect();
                                    ui.painter().add(Shape::line(points, Stroke::new(1., GREEN)));
                                    hit.on_hover_text(format!("Interpreter memory · {} recent samples · peak {:.1} MiB",row.memory.len(),peak as f64/1048576.));
                                }
                            } else {
                                ui.weak("Memory unavailable");
                            }
                            if let Some(age) = row.age {
                                ui.weak(format!("Age {}", elapsed(age)));
                            }
                            if row.cell.is_none()
                                && let Some(idle) = row.idle
                            {
                                ui.weak(format!("Idle {}", elapsed(idle)));
                            }
                        });
                    });
            }
        }
        if let Some(row) = visit
            && can_navigate
            && panel.can_visit(&self.deck, row)
        {
            let owner = row.owner.clone();
            self.continuity.cancel();
            self.drop_recent();
            self.footer_ui.dialog = None;
            self.footer_ui.runtime = Session::default();
            self.change(Some(&owner));
            ui.ctx().request_repaint();
            return;
        }
        if refresh {
            self.footer_ui.runtime.last = None;
            ui.ctx().request_repaint();
        }
        if self.deck.supports_turn_controls() {
            ui.add_space(10.);
            ui.separator();
            ui.add(Label::new(RichText::new(self.deck.title()).color(MUTED)).truncate());
            self.python_panel(ui);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kernel_jump_requires_matching_worker_and_never_reuses_memory_between_generations() {
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "a".into();
        deck.chats.entry("a".into()).or_default().loaded = true;
        deck.sessions.push(crate::deck::Summary {
            id: "b".into(),
            ..Default::default()
        });
        deck.workers.insert("b".into(), (42, 3));
        let mut panel = Session::start(&deck);
        fn sample(panel: &mut Session, deck: &Deck, generation: u64, bytes: u64) {
            panel.request = Some("r".into());
            panel.receive(
                &json!({"type":"kernel:inventory:result","request_id":"r",
                "items":[{"chat_id":"b","state":"ready","generation":generation,
                    "resources":{"process":{"pid":42,"rss_bytes":bytes}}}]}),
                deck,
            );
        }
        for bytes in 0..32 {
            sample(&mut panel, &deck, 3, bytes);
        }
        assert!(panel.can_visit(&deck, &panel.rows[0]));
        assert_eq!(panel.rows[0].memory.len(), 20);
        sample(&mut panel, &deck, 4, 100);
        assert!(!panel.can_visit(&deck, &panel.rows[0]));
        assert_eq!(panel.rows[0].memory.len(), 1);
        deck.workers.insert("b".into(), (42, 4));
        assert!(panel.can_visit(&deck, &panel.rows[0]));
        deck.sessions[0].archived = true;
        assert!(!panel.can_visit(&deck, &panel.rows[0]));
        deck.sessions[0].archived = false;
        deck.epoch += 1;
        assert!(!panel.can_visit(&deck, &panel.rows[0]));
    }

    #[test]
    fn only_current_cache_measurements_show_zero_or_warm() {
        let mut usage = crate::context::Usage::default();
        assert_eq!(measured_cache(&usage), None);
        for (count, measured, expected) in [
            (0, true, Some(0)),
            (12, true, Some(12)),
            (10, false, None),
            (30, true, None),
        ] {
            let read = usage.refresh("a");
            usage.receive(&json!({"request_id":read["request_id"],"used_tokens":20,"cached_input_tokens":count,"cached_input_tokens_reported":measured}),&Value::Null);
            assert_eq!(measured_cache(&usage), expected);
        }
        usage.disconnect();
        assert_eq!(measured_cache(&usage), None);
    }

    #[test]
    fn inventory_requires_a_matching_connection_chat_and_single_owner() {
        let mut deck = Deck::default();
        deck.epoch = 3;
        deck.active = "a".into();
        let mut panel = Session::start(&deck);
        let row = json!({"chat_id":"a","state":"ready","generation":4,"queued_cells":1});
        let mut frame = json!({"type":"kernel:inventory:result","request_id":"r","items":[row]});
        panel.receive(&frame, &deck);
        assert!(!panel.fresh());
        panel.request = Some("r".into());
        panel.receive(&frame, &deck);
        assert_eq!(panel.status(&deck).0, "Ready");
        deck.epoch += 1;
        assert!(!panel.current(&deck));
        deck.epoch -= 1;
        deck.active = "b".into();
        assert!(!panel.current(&deck));
        deck.active = "a".into();
        frame["items"] = json!([row, row]);
        panel.request = Some("r".into());
        panel.receive(&frame, &deck);
        assert!(!panel.fresh());
    }
}
