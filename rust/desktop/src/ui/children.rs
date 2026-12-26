use super::*;
use crate::deck::children::{Agent, Detail, Inspection, Snapshot};
mod timeline;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Refresh,
    Detail(usize),
    Back,
}

fn label(row: &Agent) -> &str {
    if row.name.trim().is_empty() {
        &row.id
    } else {
        &row.name
    }
}

fn roster(ui: &mut Ui, snapshot: &Snapshot) -> Option<Action> {
    if snapshot.total == 0 {
        ui.weak("No child agents in this chat.");
        return None;
    }
    ui.label(
        RichText::new(format!(
            "{} total   ·   {} active   ·   {} blocked",
            snapshot.total, snapshot.active, snapshot.blocked
        ))
        .monospace()
        .size(11.5)
        .color(SECONDARY),
    );
    if snapshot.total > snapshot.rows.len() as u64 {
        ui.weak(format!("Partial list · {} shown. Nested agents are hidden when their parent falls outside this list.",snapshot.rows.len()));
    }
    let mut action = timeline::lanes(ui, snapshot);
    for (index, row) in snapshot.rows.iter().enumerate() {
        ui.separator();
        ui.push_id(&row.id, |ui| {
            let wide = ui.available_width() >= 362.;
            let status = |ui: &mut Ui| {
                let (r, hit) = ui.allocate_exact_size(vec2(80., 20.), Sense::hover());
                fit_font(
                    ui.painter(),
                    r,
                    &row.status,
                    FontId::monospace(11.5),
                    timeline::color(row),
                );
                hit.widget_info(|| WidgetInfo::labeled(Role::Label, hit.enabled(), &row.status));
                hit.on_hover_text(&row.status);
                ui.add(
                    Label::new(RichText::new(format!("Run {}", row.generation)).weak()).truncate(),
                );
            };
            ui.horizontal(|ui| {
                let (number, _) = ui.allocate_exact_size(vec2(22., 20.), Sense::hover());
                ui.painter().text(
                    number.left_center(),
                    Align2::LEFT_CENTER,
                    format!("{:02}", index + 1),
                    FontId::monospace(11.),
                    timeline::color(row),
                );
                let reserved = if wide { 236. } else { 83. };
                let w = (ui.available_width() - reserved).max(1.);
                ui.allocate_ui_with_layout(
                    vec2(w, 20.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(w);
                        ui.add(
                            Label::new(RichText::new(label(row)).font(forms::strong(ui, 13.)))
                                .truncate(),
                        )
                        .on_hover_text(&row.id);
                    },
                );
                if row.cleanup.is_none() {
                    if wide {
                        ui.allocate_ui_with_layout(
                            vec2(142., 20.),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(142.);
                                status(ui);
                            },
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Inspect").clicked() {
                            action = Some(Action::Detail(index));
                        }
                    });
                }
            });
            if let Some(status) = &row.cleanup {
                ui.weak(format!("Cleanup · {status}"));
                return;
            }
            if !wide || row.outcome == "blocked" {
                ui.horizontal_wrapped(|ui| {
                    if !wide {
                        status(ui);
                    }
                    if row.outcome == "blocked" {
                        ui.colored_label(timeline::color(row), "Reported blocked");
                    }
                });
            }
            if let Some(parent) = row
                .parent
                .as_ref()
                .and_then(|id| snapshot.rows.iter().find(|r| r.id == *id))
            {
                ui.add(
                    Label::new(RichText::new(format!("Parent · {}", label(parent))).weak())
                        .truncate(),
                );
            }
            if !row.task.is_empty() {
                ui.add(Label::new(&row.task).truncate())
                    .on_hover_text(&row.task);
            }
        });
    }
    action
}

fn detail(ui: &mut Ui, agent: &Agent, d: &Detail) {
    ui.label(RichText::new(label(agent)).font(forms::strong(ui, 16.)));
    ui.monospace(&agent.id);
    ui.label(format!("Run {} · {}", agent.generation, agent.status));
    if !agent.task.is_empty() {
        ui.label(&agent.task);
    }
    for msg in [&d.reason, &d.error] {
        if !msg.is_empty() {
            ui.label(msg);
        }
    }
    ui.separator();
    ui.strong("Agent report");
    ui.weak("Reported by the agent. Verify important results independently.");
    if agent.outcome != "unreported" {
        ui.monospace(&agent.outcome);
    }
    if !d.summary.is_empty() {
        ui.label(&d.summary);
    }
    if !d.report.is_empty() && d.report != d.summary {
        ui.label(&d.report);
    }
    if d.report.is_empty() && d.summary.is_empty() {
        ui.weak("No report available.");
    }
    if d.truncated {
        ui.weak("The report was shortened.");
    }
    if let Some(receipts) = &d.receipts {
        ui.separator();
        ui.strong("Native tool receipts");
        if receipts.rows.is_empty() {
            ui.weak("No receipts returned for this run.");
        } else {
            ui.weak("Current run · Latest requests first");
            for item in &receipts.rows {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(&item.kind);
                    ui.label(item.status);
                });
            }
        }
        if receipts.truncated {
            ui.weak("Earlier receipts are omitted.");
        }
    }
    ui.separator();
    ui.strong("Recent operations");
    if d.activity.is_empty() {
        ui.weak("No work records in this view.");
    }
    for item in &d.activity {
        ui.horizontal_wrapped(|ui| {
            ui.monospace(&item.kind);
            ui.label(&item.status);
            if agent.run.is_none() || item.run.is_none() {
                ui.weak("Run unknown");
            } else if item.run != agent.run {
                ui.weak("Other run");
            }
        });
    }
    if d.more_activity {
        ui.weak("Only the most recent 50 operations are shown.");
    }
}

fn panel(ui: &mut Ui, agents: &Inspection) -> Option<Action> {
    let state = agents.state();
    let waiting = agents.waiting();
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if state.is_some_and(|s| s.detail.is_some()) {
            if ui.add(Button::new("Back to agents")).clicked() {
                action = Some(Action::Back);
            }
        } else {
            ui.strong("Child agents");
        }
        if ui
            .add_enabled(!waiting, Button::new("Refresh list"))
            .clicked()
        {
            action = Some(Action::Refresh);
        }
    });
    if waiting {
        ui.weak("Reading agent activity…");
        return None;
    }
    ui.separator();
    let Some(state) = state else {
        ui.weak("Refresh to read agents in this chat.");
        return action;
    };
    if !state.notice.is_empty() {
        ui.label(state.notice);
    }
    if let Some(snapshot) = &state.snapshot {
        if let Some(d) = &state.detail {
            detail(ui, &snapshot.rows[d.index], d);
        } else {
            action = action.or_else(|| roster(ui, snapshot));
        }
    }
    action
}

impl Desktop {
    pub(super) fn request_agents(&mut self, index: Option<usize>) {
        if self.windows.contains(&self.deck.active) {
            return;
        }
        let cmd = self.deck.read_agents(index);
        self.post(cmd)
    }
    pub(super) fn agents_panel(&mut self, ui: &mut Ui) {
        if !self.deck.ready() || self.windows.contains(&self.deck.active) {
            ui.weak("Wait for this chat to be available.");
            return;
        }
        match panel(ui, &self.deck.agents) {
            Some(Action::Refresh) => self.request_agents(None),
            Some(Action::Detail(index)) => self.request_agents(Some(index)),
            Some(Action::Back) => self.deck.agents.back(),
            None => (),
        }
    }
    pub(super) fn pinned_agents(&mut self, ui: &mut Ui, toggle: Rect, body: Rect) -> bool {
        if !self.pinned {
            return false;
        }
        if ui
            .put(
                toggle,
                Button::new(if self.pinned_roster { "Chat" } else { "Agents" }),
            )
            .clicked()
        {
            self.pinned_roster = !self.pinned_roster;
            if self.pinned_roster {
                self.request_agents(None);
            } else {
                self.deck.agents.clear();
            }
        }
        if !self.pinned_roster {
            return false;
        }
        let mut content = sub(ui, body.shrink(14.), "chat-agents");
        ScrollArea::vertical()
            .id_salt((
                "agents",
                self.deck.agents.state().is_some_and(|s| s.detail.is_some()),
            ))
            .auto_shrink([false, false])
            .show(&mut content, |ui| self.agents_panel(ui));
        true
    }
}
#[cfg(test)]
#[test]
fn compact_agent_and_report_views_label_unverified_text_and_skip_hidden_fields() {
    use serde_json::json;
    let mut deck = Deck::default();
    deck.online(42);
    deck.active = "here".into();
    deck.recovery.native = true;
    deck.chats.entry(deck.active.clone()).or_default().loaded = true;
    let mut child = json!({"child_id":"alpha","child_chat_id":"childchat_agent","parent_chat_id":"here",
        "run_id":"c".repeat(48),
        "run_generation":3,"name":"Plan","status":"completed","task":"Find options","cleanup":null,
        "started_at":1710032841.6,"completed_at":1710032844.2,
        "outcome":{"status":"blocked","independently_verified":false},"project_roots":["HIDDEN"]});
    let req = deck.read_agents(None).unwrap();
    deck.ingest(json!({"type":"children:snapshot","schema":"variant1.children-snapshot.v1","session_id":"here",
        "request_id":req["request_id"],"total":1,"active":0,"blocked":1,"revision":9,"children":[child],"truncated":false}));
    let inspect = |deck: &Deck, w: f32| {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, 760.))),
            ..Default::default()
        };
        let mut output =
            Context::default().run_ui(raw, |ui| assert!(panel(ui, &deck.agents).is_none()));
        output.textures_delta.clear();
        output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let Shape::Text(t) = shape.shape else {
                    return None;
                };
                assert!(shape.clip_rect.contains(t.visual_bounding_rect().center()));
                Some(t.galley.text().to_owned())
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    for width in [235., 550.] {
        let text = inspect(&deck, width);
        assert!(
            text.contains("Inspect")
                && text.contains("2.6 s")
                && text.contains("Reported blocked")
                && !text.contains("HIDDEN")
        );
    }
    let cmd = deck.read_agents(Some(0)).unwrap();
    child["report"] = "Partial report".into();
    child["report_truncated"] = true.into();
    child["error"] = "".into();
    child["terminal_reason"] = "".into();
    deck.ingest(json!({"type":"children:detail","schema":"variant1.child-detail.v1","session_id":"here",
        "request_id":cmd["request_id"],"revision":9,"child":child,"activity":[],"activity_revision":2,
        "native_receipts":{"schema":"variant1.child-receipts.v1","parent_chat_id":"here","child_id":"alpha",
             "child_chat_id":"childchat_agent","run_id":"c".repeat(48),"run_generation":3,"truncated":true,
             "items":[{"receipt_id":"e".repeat(64),"kind":"read_file","status":"unknown_effect"}]},
        "activity_provenance":"canonical_work_operations","truncated":false}));
    for width in [235., 550.] {
        let text = inspect(&deck, width);
        assert!(
            text.contains("Partial report")
                && text.contains("shortened")
                && text.contains("independently")
                && text.contains("Native tool receipts")
                && text.contains("read_file")
                && text.contains("Effect unknown")
                && text.contains("Earlier receipts")
                && !text.contains(&"e".repeat(64))
                && !text.contains("HIDDEN")
        );
    }
}
