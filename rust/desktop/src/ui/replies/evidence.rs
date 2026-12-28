//! Turn-scoped, user-requested evidence. This view never opens a path,
//! runs a check, fetches an artifact, or sends the answer back to the model.
use super::*;
use crate::{
    art::{RAISED, SECONDARY},
    deck::{
        Deck, Line, Outcome, Step,
        evidence::{
            Action, Evidence, Intent, Item, Kind, Pin, Report, State, Status, Verification,
        },
    },
    ui::{Desktop, Pane},
    widgets::forms,
};
use std::{collections::HashMap, time::Instant};

mod cards;
#[cfg(test)]
mod tests;

const AMBER: Color32 = Color32::from_rgb(239, 194, 94);

pub(in crate::ui) enum Decision {
    Evidence(Intent),
    Review,
    ReviewPath { run: String, id: String },
    Recent,
}

impl Desktop {
    pub(in crate::ui) fn evidence_recent_available(&self) -> bool {
        self.deck.turn_changes
            && self.deck.supports_turn_controls()
            && self.recent_available()
            && self.commands_available()
            && !self.tools.writing()
    }

    pub(in crate::ui) fn evidence_review_available(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        {
            #[cfg(target_os = "macos")]
            if self.files.changes.reviewing_change() {
                return false;
            }
            self.deck.evidence_project()
                && self.project_owner()
                && self.commands_available()
                && !self.files.busy()
                && !self.files.changes.busy()
                && self.files.changes.live.held.is_none()
                && self.files_owner().is_some()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        false
    }

    pub(in crate::ui) fn evidence_intent(&mut self, ctx: &Context, intent: Decision) {
        match intent {
            Decision::Evidence(action) => {
                let read = self.deck.evidence_action(action, Instant::now());
                self.post(read);
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Decision::Review | Decision::ReviewPath { .. } if self.evidence_review_available() => {
                let Some(owner) = self.files_owner() else {
                    return;
                };
                let target = if let Decision::ReviewPath { run, id } = intent {
                    let Some(target) = self.deck.review_target(&run, &id) else {
                        return;
                    };
                    Some(target)
                } else {
                    None
                };
                if self.dock.visible(Pane::Changes) {
                    self.dock.reveal(Pane::Changes);
                } else {
                    self.toggle_pane(Pane::Changes);
                }
                // Opening the pane may already have requested the list. Only
                // the existing Review picker can request a diff by row index.
                let changes = &mut self.files.changes;
                if changes.open && !changes.busy() {
                    changes.request(&owner, self.deck.epoch, None);
                }
                if changes.active(&owner, self.deck.epoch) {
                    crate::ui::changes::focus_list(ctx, &owner, self.deck.epoch, target);
                }
            }
            Decision::Review | Decision::ReviewPath { .. } => (),
            Decision::Recent if self.evidence_recent_available() => {
                self.footer_ui.open_kernels();
                self.request_recent();
            }
            Decision::Recent => (),
        }
    }
}

#[derive(Default)]
struct Run {
    last: usize,
    uncertain: usize,
}

pub(in crate::ui) struct Rail<'a> {
    owner: &'a str,
    runs: HashMap<&'a str, Run>,
    inspection: Vec<&'a crate::deck::ToolStep>,
    sources: [Option<Rect>; 2],
    jump: bool,
    view: Option<&'a Evidence>,
    review: bool,
    recent: bool,
    pub(in crate::ui) intent: Option<Decision>,
}

fn mono(text: impl Into<String>, color: Color32) -> RichText {
    RichText::new(text).monospace().size(11.5).color(color)
}

fn toggle(ui: &mut Ui, title: &str, expanded: bool) -> bool {
    let response = ui.add(
        Button::new(
            RichText::new(title)
                .font(forms::strong(ui, 12.))
                .color(PAPER),
        )
        .fill(if expanded { RAISED } else { PANEL })
        .stroke(Stroke::NONE)
        .small()
        .wrap(),
    );
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_expanded(expanded));
    response.clicked()
}

fn counts(items: &[Item]) -> String {
    let mut parts = Vec::new();
    for (status, name) in [
        (Status::UnknownEffect, "unknown"),
        (Status::Pending, "pending"),
        (Status::Error, "failed"),
    ] {
        let n = items.iter().filter(|i| i.status == status).count();
        if n > 0 {
            parts.push(format!("{n} {name}"));
        }
    }
    for (kind, name) in [
        (Kind::Patch, "patch"),
        (Kind::Check, "command"),
        (Kind::Cell, "cell"),
        (Kind::Artifact, "output"),
        (Kind::Tool, "tool"),
    ] {
        let n = items.iter().filter(|i| i.kind == kind).count();
        if n > 0 {
            let plural = if n == 1 {
                ""
            } else if kind == Kind::Patch {
                "es"
            } else {
                "s"
            };
            parts.push(format!("{n} {name}{plural}"));
        }
    }
    parts.join("  ·  ")
}

fn inspect(ui: &mut Ui, tools: &[&crate::deck::ToolStep]) {
    if tools.is_empty() {
        return;
    }
    let key = ui.make_persistent_id("inspect tools");
    let open = ui.data(|d| d.get_temp::<bool>(key).unwrap_or_default());
    if toggle(
        ui,
        if open {
            "Hide execution"
        } else {
            "Inspect execution"
        },
        open,
    ) {
        ui.data_mut(|d| d.insert_temp(key, !open));
    }
    if open {
        ui.weak("Tool calls in recorded order");
        for (i, tool) in tools.iter().enumerate() {
            ui.push_id(i, |ui| super::run::tool_row(ui, tool));
        }
    }
}

impl<'a> Rail<'a> {
    pub(in crate::ui) fn new(deck: &'a Deck, review: bool, recent: bool) -> Self {
        let view = deck.evidence_view();
        let mut runs = HashMap::<_, Run>::new();
        let mut inspection = Vec::new();
        let open = view.and_then(|v| v.panel.as_ref()).map(|p| p.run.as_str());
        if let Some(chat) = deck.current().filter(|_| view.is_some()) {
            // Steering may split a run across several replies. Offer its record
            // only once, after the last visible answer belonging to that run.
            let lines = deck
                .earlier_lines()
                .map_or(chat.lines.as_slice(), |(rows, _)| rows);
            for (index, line) in lines.iter().enumerate() {
                if let Some(run) = line.evidence_run(&deck.active)
                    && !chat.pending.as_ref().is_some_and(|turn| turn.run == run)
                {
                    let summary = runs.entry(run).or_default();
                    summary.last = index;
                    for step in &line.steps {
                        if let Step::Tool(tool) = step {
                            if matches!(tool.outcome, Outcome::Unknown | Outcome::Running) {
                                summary.uncertain += 1;
                            }
                            if Some(run) == open {
                                inspection.push(tool);
                            }
                        }
                    }
                }
            }
        }
        Self {
            owner: &deck.active,
            view,
            runs,
            inspection,
            review,
            recent,
            sources: [None; 2],
            jump: false,
            intent: None,
        }
    }

    pub(in crate::ui) fn answer(&mut self, ui: &mut Ui, line: &Line, index: usize) {
        let Some(view) = self.view else { return };
        let Some(run) = line.evidence_run(self.owner) else {
            return;
        };
        let Some(summary) = self.runs.get(run).filter(|s| s.last == index) else {
            return;
        };
        let uncertain = summary.uncertain;
        let panel = view.panel.as_ref().filter(|p| p.run == run);
        ui.push_id(("changes", run, index), |ui| {
            let header = ui.horizontal_wrapped(|ui| {
                let title = if panel.is_some() { "Hide changes" } else { "What changed?" };
                if toggle(ui, title, panel.is_some()) {
                    let action = if panel.is_some() { Intent::Close } else { Intent::Read(run.into()) };
                    self.intent = Some(Decision::Evidence(action));
                }
                let recorded = panel.is_some_and(|p| {
                    matches!(&p.state, State::Ready(r) if !r.items.is_empty())
                });
                if uncertain > 0 && !recorded {
                    ui.label(mono(format!("{uncertain} unconfirmed"), AMBER));
                }
                for (slot, pin) in view.pins.iter().enumerate() {
                    let name = if slot == 0 { "View pin A" } else { "View pin B" };
                    if pin.run == run && ui.small_button(name).clicked() {
                        self.jump = true;
                    }
                }
                if let Some(panel) = panel {
                    if let State::Ready(report) = &panel.state && !report.items.is_empty() {
                        ui.add(Label::new(mono(counts(&report.items), SECONDARY)).wrap());
                    }
                    let hint = "Read these outcomes again without repeating any action.";
                    if !matches!(panel.state, State::Loading { .. })
                        && ui.small_button("Refresh").on_hover_text(hint).clicked() {
                        self.intent = Some(Decision::Evidence(Intent::Read(run.into())));
                    }
                }
            }).response;
            for (slot, pin) in view.pins.iter().enumerate() {
                if pin.run == run {
                    self.sources[slot] = Some(header.rect);
                }
            }
            if let Some(panel) = panel {
                Frame::NONE.fill(PANEL).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    match &panel.state {
                        State::Loading {..} => { ui.weak("Reading this run…"); }
                        State::Unavailable => {
                            ui.colored_label(AMBER, "Run unavailable. Check the destination before repeating an action.");
                        }
                        State::Ready(report) => self.report(ui, view, run, report),
                    }
                    inspect(ui, &self.inspection);
                });
            }
        });
        ui.add_space(10.);
    }

    fn report(&mut self, ui: &mut Ui, view: &Evidence, run: &str, report: &Report) {
        if report
            .items
            .iter()
            .any(|item| matches!(item.status, Status::UnknownEffect | Status::Pending))
        {
            ui.colored_label(
                AMBER,
                "Check the destination before repeating an unconfirmed action.",
            );
        }
        if report.truncated {
            ui.colored_label(AMBER, "Partial record. Some items are omitted.");
        } else if report.items.is_empty() {
            ui.weak("No recorded outcomes for this run.");
        }
        let mut review = false;
        for item in &report.items {
            ui.separator();
            ui.push_id(&item.id, |ui| {
                if let Some(action) = cards::row(ui, view, run, item) {
                    self.intent = Some(Decision::Evidence(action));
                }
                if self.review && item.review_path().is_some() && ui
                    .small_button("Review current path")
                    .on_hover_text("Filter current Git changes by this exact path. Choose a staged or unstaged row to inspect its diff.")
                    .clicked()
                {
                    self.intent = Some(Decision::ReviewPath {run: run.into(), id: item.id.clone()});
                }
            });
            review |= matches!(item.kind, Kind::Patch | Kind::Artifact) && item.path.is_some();
        }
        if review
            && self.review
            && ui
                .small_button("Review project changes")
                .on_hover_text(
                    "Open Review for the current project. This includes edits from other runs.",
                )
                .clicked()
        {
            self.intent = Some(Decision::Review);
        }
        if self.recent
            && report.items.iter().any(|i| i.kind == Kind::Cell)
            && ui
                .small_button("Recent Python cells")
                .on_hover_text(
                    "Check the generation and cell number against this chat’s recent cells.",
                )
                .clicked()
        {
            self.intent = Some(Decision::Recent);
        }
    }

    pub(in crate::ui) fn footer(&mut self, ui: &mut Ui) {
        let Some(view) = self.view.filter(|v| !v.pins.is_empty()) else {
            return;
        };
        ui.push_id("pinned results", |ui| {
            if let Some(action) = cards::comparison(ui, &view.pins, self.sources, self.jump) {
                self.intent = Some(Decision::Evidence(action));
            }
        });
    }
}
