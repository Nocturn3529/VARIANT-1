//! Inline record of public tool activity. Marks represent calls in order,
//! not elapsed time or a prediction of how much work remains.
use super::*;
use crate::art::{RAISED, SECONDARY};
use crate::deck::{Outcome, PendingTurn, ReasoningSource, Step, ToolStep, turns::Pause};
use crate::ui::{settings, sidebar::Manager};
use crate::widgets::{fit_font, forms};

const WAIT: Color32 = Color32::from_rgb(239, 194, 94);

fn tone(state: &Outcome) -> Color32 {
    match state {
        Outcome::Completed | Outcome::Running => GREEN,
        Outcome::Failed => Color32::LIGHT_RED,
        Outcome::Unknown => WAIT,
        Outcome::Skipped | Outcome::Cancelled => MUTED,
    }
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.)
    }
}

fn title(tool: &ToolStep) -> String {
    let name = &tool.name;
    let text = match tool.outcome {
        Outcome::Running => format!("Running {name}…"),
        Outcome::Completed => format!("Ran {name}"),
        Outcome::Skipped => format!("Skipped {name}"),
        Outcome::Cancelled => format!("{name} stopped"),
        Outcome::Failed => format!("{name} failed"),
        Outcome::Unknown => format!("{name} · result unconfirmed"),
    };
    if let Some(ms) = tool.duration {
        format!("{text}  ·  {}", duration(ms))
    } else {
        text
    }
}

fn pulse(ui: &Ui, rect: Rect) -> f32 {
    if !ui.is_rect_visible(rect) || !ui.is_enabled() || settings::reduced_motion(ui.ctx()) {
        return 1.;
    }
    let (now, focused) = ui.input(|i| (i.time, i.focused));
    if !focused {
        return 1.;
    }
    ui.ctx().request_repaint_after(Duration::from_millis(85));
    0.76 + 0.24 * (now as f32 * 3.2).sin()
}

pub(in crate::ui) fn status(ui: &mut Ui, turn: &PendingTurn, pause: Pause, waiting: Option<&str>) {
    let (label, color, live) = if turn.stopping {
        ("Stopping…", MUTED, false)
    } else if let Some(reason) = waiting {
        (reason, WAIT, false)
    } else if pause == Pause::Paused {
        ("Paused", WAIT, false)
    } else if pause == Pause::Pausing {
        ("Pausing after the current step…", WAIT, false)
    } else if turn
        .steps
        .iter()
        .any(|s| matches!(s,Step::Tool(t) if t.outcome==Outcome::Running))
    {
        // The active tool names and moving marks already identify this state.
        return;
    } else if !turn.reply.is_empty() {
        ("Writing reply", GREEN, true)
    } else {
        ("Working…", GREEN, true)
    };
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(23., 18.), Sense::hover());
        let level = if live { pulse(ui, r) } else { 1. };
        for (i, h) in [4., 10., 7., 13., 5.].into_iter().enumerate() {
            let center = r.left_center() + vec2(2. + 4. * i as f32, 0.);
            let height = if live {
                h * if i % 2 == 0 { level } else { 1.5 - level }
            } else {
                6.
            };
            ui.painter().rect_filled(
                Rect::from_center_size(center, vec2(2., height.round())),
                0.,
                color,
            );
        }
        ui.add(Label::new(RichText::new(label).monospace().size(11.5).color(color)).wrap());
    });
}

// Keep the receipt compact for very long runs. All calls remain available
// through the list, including steps outside this rolling window.
fn marks(ui: &mut Ui, tools: &[&ToolStep], picked: &mut Option<Id>) {
    let width = ui.available_width();
    if width < 60. || tools.is_empty() {
        return;
    }
    let capacity = (width / 26.).floor().clamp(1., 32.) as usize;
    let count = capacity.min(tools.len());
    let start = tools.len() - count;
    let pitch = (width / count as f32).min(33.);
    let (row, _) = ui.allocate_exact_size(vec2(pitch * count as f32, 20.), Sense::hover());
    if !ui.is_rect_visible(row) {
        return;
    }
    let p = ui.painter();
    for (i, &tool) in tools.iter().enumerate().skip(start) {
        let r = Rect::from_min_size(
            row.min + vec2(pitch * (i - start) as f32, 0.),
            vec2(pitch, row.height()),
        );
        let hit = ui.interact(r, ui.scope_id().with(("call", &tool.id)), Sense::click());
        let selected = Some(Id::unique(&tool.id)) == *picked;
        let hot = hit.hovered() || hit.has_focus();
        let label = format!("Call {} of {} · {}", i + 1, tools.len(), title(tool));
        hit.widget_info(|| WidgetInfo::selected(Role::Button, hit.enabled(), selected, &label));
        if hit
            .on_hover_text(label)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            *picked = (!selected).then_some(Id::unique(&tool.id));
            ui.ctx().request_repaint();
        }
        let active = tool.outcome == Outcome::Running;
        let intensity = if hot || selected {
            1.
        } else if active {
            pulse(ui, r)
        } else if tool.outcome == Outcome::Completed {
            0.64
        } else {
            0.94
        };
        let color = tone(&tool.outcome).gamma_multiply(intensity);
        let height = if active || hot || selected { 7. } else { 4. };
        let bar = Rect::from_center_size(r.center(), vec2(pitch - 4., height));
        match tool.outcome {
            Outcome::Failed => {
                p.rect_filled(bar, 0., color);
                p.vline(r.center().x, r.top() + 2. ..=r.bottom() - 2., (2., color));
            }
            Outcome::Unknown | Outcome::Skipped | Outcome::Cancelled => {
                let mut left = bar.left();
                while left < bar.right() {
                    let right = (left + 4.).min(bar.right());
                    p.rect_filled(
                        Rect::from_min_max(pos2(left, bar.top()), pos2(right, bar.bottom())),
                        0.,
                        color,
                    );
                    left += 7.;
                }
            }
            _ => {
                p.rect_filled(bar, 0., color);
            }
        }
        if selected {
            p.hline(bar.x_range(), r.bottom() - 1., (1., PAPER));
        }
    }
}

fn output(ui: &mut Ui, tool: &ToolStep) {
    if !tool.preview.is_empty() {
        Frame::NONE.fill(PANEL).inner_margin(8).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                Label::new(
                    RichText::new(&tool.preview)
                        .monospace()
                        .size(12.)
                        .color(SECONDARY),
                )
                .selectable(true)
                .wrap(),
            );
        });
    }
}

pub(super) fn tool_row(ui: &mut Ui, tool: &ToolStep) {
    let color = match tool.outcome {
        Outcome::Completed => SECONDARY,
        _ => tone(&tool.outcome),
    };
    let text = title(tool);
    if tool.preview.is_empty() {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(14., 14.), Sense::hover());
            ui.painter().rect_filled(
                Rect::from_center_size(r.center(), Vec2::splat(5.)),
                0.,
                tone(&tool.outcome),
            );
            ui.add(Label::new(RichText::new(&text).size(12.).color(color)).truncate())
                .on_hover_text(text);
        });
    } else {
        CollapsingHeader::new(RichText::new(text).size(12.).color(color))
            .id_salt(("tool", &tool.id))
            .show(ui, |ui| output(ui, tool));
    }
}

#[derive(Default, Clone, Copy)]
struct View {
    list: bool,
    failures: bool,
    picked: Option<Id>,
}

pub(in crate::ui) fn activity(
    ui: &mut Ui,
    steps: &[Step],
    turn_active: bool,
    manager: &mut Manager,
) {
    let key = ui.make_persistent_id("tool display");
    let mut view = ui.data(|d| d.get_temp::<View>(key)).unwrap_or_default();
    let tools = steps
        .iter()
        .filter_map(|s| if let Step::Tool(t) = s { Some(t) } else { None })
        .collect::<Vec<_>>();
    let (summary, failed) = transcript::totals(steps);
    view.failures &= failed;
    if !tools.is_empty() {
        let live = tools.iter().any(|tool| tool.outcome == Outcome::Running);
        let visible = view.list || view.failures;
        let mut inline = false;
        let draw_marks = |ui: &mut Ui, view: &mut View| {
            let before = view.picked;
            marks(ui, &tools, &mut view.picked);
            if before != view.picked {
                view.list = false;
            }
        };
        ui.horizontal_wrapped(|ui| {
            let caption = if visible { "Hide tools" } else { "Tools" };
            let toggle = ui.add(
                Button::new(
                    RichText::new(caption)
                        .font(forms::strong(ui, 12.))
                        .color(PAPER),
                )
                .fill(RAISED)
                .stroke(Stroke::NONE)
                .small(),
            );
            ui.ctx()
                .accesskit_node_builder(toggle.id, |n| n.set_expanded(visible));
            if toggle.clicked() {
                view = View {
                    list: !visible,
                    ..View::default()
                };
            }
            ui.add(
                Label::new(
                    RichText::new(summary)
                        .monospace()
                        .size(11.)
                        .color(if failed {
                            Color32::LIGHT_RED
                        } else if live {
                            GREEN
                        } else {
                            MUTED
                        }),
                )
                .wrap(),
            );
            if failed
                && ui
                    .small_button(if view.failures {
                        "All tools"
                    } else {
                        "Failures only"
                    })
                    .clicked()
            {
                view.failures = !view.failures;
                view.list = true;
                view.picked = None;
            }
            inline = !view.failures
                && ui.available_width() >= (tools.len() as f32 * 26.).clamp(60., 340.);
            if inline {
                draw_marks(ui, &mut view);
            }
        });
        if !view.failures {
            if !inline {
                draw_marks(ui, &mut view);
            }
            if !view.list {
                if let Some(tool) = view
                    .picked
                    .and_then(|id| tools.iter().find(|tool| Id::unique(&tool.id) == id))
                {
                    ui.add(
                        Label::new(RichText::new(title(tool)).size(12.).color(SECONDARY)).wrap(),
                    );
                    output(ui, tool);
                }
                if live {
                    for tool in tools.iter().filter(|s| s.outcome == Outcome::Running) {
                        if view.picked == Some(Id::unique(&tool.id)) {
                            continue;
                        }
                        let (r, hit) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 19.), Sense::hover());
                        let text = title(tool);
                        hit.widget_info(|| WidgetInfo::labeled(Role::Label, hit.enabled(), &text));
                        if ui.is_rect_visible(r) {
                            fit_font(ui.painter(), r, &text, FontId::proportional(12.), SECONDARY);
                            hit.on_hover_text(text);
                        }
                    }
                }
            }
        }
        ui.data_mut(|d| d.insert_temp(key, view));
    }
    for step in steps {
        match step {
            Step::Tool(tool)
                if view.list && (!view.failures || tool.outcome == Outcome::Failed) =>
            {
                tool_row(ui, tool)
            }
            Step::Summary(summary) if !view.failures && !summary.text.is_empty() => {
                // A single passage may span several transport frames. Give it
                // just one disclosure, even when tools or the other stream
                // delivered updates between pages.
                let pages = |source| {
                    steps.iter().filter_map(move |step| match step {
                        Step::Summary(page)
                            if page.source == source
                                && page.segment == summary.segment
                                && !page.text.is_empty() =>
                        {
                            Some(page)
                        }
                        _ => None,
                    })
                };
                if pages(summary.source)
                    .next()
                    .is_some_and(|first| first.id != summary.id)
                {
                    continue;
                }
                let running = pages(summary.source).any(|page| page.running);
                let (title, expanded, hint) = match summary.source {
                    ReasoningSource::Text => (
                        "Reasoning",
                        "Expanded reasoning",
                        "Text returned by the model.",
                    ),
                    ReasoningSource::Summary => {
                        // Two streams can briefly carry the same passage. If they
                        // diverge on a later update, show both again.
                        if pages(ReasoningSource::Text)
                            .map(|p| (p.page, &p.text))
                            .eq(pages(ReasoningSource::Summary).map(|p| (p.page, &p.text)))
                        {
                            continue;
                        }
                        (
                            "Reasoning summary",
                            "Expanded summary",
                            "Summary returned by the provider.",
                        )
                    }
                };
                let (label, color) = if running {
                    (format!("{title} · live"), GREEN)
                } else {
                    (title.to_owned(), SECONDARY)
                };
                // A summary can finish before the turn's tools and reply. Keep the
                // reader's choice across revisions, then start saved replies folded.
                let header =
                    CollapsingHeader::new(RichText::new(label).monospace().size(12.).color(color))
                        .id_salt(("provider_text", &summary.id, turn_active))
                        .default_open(turn_active)
                        .show(ui, |ui| {
                            // Keep provider output inert and selectable. The transcript
                            // owns scrolling, including when reading earlier updates.
                            for page in pages(summary.source) {
                                ui.add(
                                    Label::new(RichText::new(&page.text).size(13.).color(PAPER))
                                        .wrap()
                                        .selectable(true),
                                );
                            }
                            let rect = ui.min_rect();
                            if ui.is_rect_visible(rect) {
                                ui.painter().vline(
                                    rect.left() - 7.,
                                    rect.y_range(),
                                    (1.5, if running { GREEN } else { EDGE }),
                                );
                            }
                        });
                manager.watch(title, &header.header_response);
                if header.fully_open() {
                    manager.watch(expanded, &header.header_response);
                }
                header.header_response.on_hover_text(hint);
            }
            _ => (),
        }
    }
    ui.add_space(3.);
}

#[cfg(test)]
mod tests;
