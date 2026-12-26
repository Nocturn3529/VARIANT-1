use super::*;
use crate::deck::{Line, Outcome, Step, transcript::Save};
use crate::ui::{Desktop, Pane, token_count};
mod trail;

fn local_time(seconds: i64) -> Option<String> {
    let time = chrono::DateTime::from_timestamp_secs(seconds)?.with_timezone(&chrono::Local);
    Some(time.format("%b %-d · %H:%M").to_string())
}

pub(in crate::ui) fn details(ui: &mut Ui, input: &crate::context::Input) {
    if let Some(when) = input
        .captured
        .filter(|s| (0.0..253402300800.0).contains(s))
        .and_then(|s| local_time(s as i64))
    {
        ui.weak(format!("Measured {when}"));
    }
    if let Some(reserve) = input.reserve {
        ui.weak(format!(
            "{} tokens reserved for the reply",
            token_count(reserve)
        ));
        if let Some(left) = input.remaining() {
            ui.weak(format!(
                "{} tokens free after reserve",
                token_count(left.saturating_sub(reserve))
            ));
        }
    } else {
        ui.weak("Reply reserve unknown");
    }
    let Some(counts) = input.breakdown else {
        return;
    };
    let series = [
        ("Messages", GREEN),
        ("Tools", Color32::from_rgb(133, 186, 246)),
        ("Other", Color32::from_gray(164)),
    ];
    ui.add_space(3.);
    ui.weak("Estimated input mix");
    if input.tokens > 0 {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.), Sense::hover());
        let mut x = rect.left();
        for ((_, color), count) in series.into_iter().zip(counts) {
            let right = (x + rect.width() * (count as f32 / input.tokens as f32)).min(rect.right());
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(x, rect.top()), pos2(right, rect.bottom())),
                0.,
                color,
            );
            x = right;
        }
    }
    ui.horizontal_wrapped(|ui| {
        for ((name, color), count) in series.into_iter().zip(counts) {
            ui.colored_label(color, format!("{name} {}", token_count(count)));
        }
    });
}

pub(in crate::ui) fn label(
    ui: &mut Ui,
    user: bool,
    number: usize,
    meta: Option<&crate::deck::transcript::Metadata>,
) {
    let empty = crate::deck::transcript::Metadata::default();
    let meta = meta.unwrap_or(&empty);
    let time = meta.seconds.and_then(local_time);
    let (save, color) = match meta.save {
        Save::Unknown => (None, MUTED),
        Save::Saved => (Some("Saved"), MUTED),
        Save::Warning => (Some("Save warning · Check history"), Color32::LIGHT_YELLOW),
        Save::Unconfirmed => (
            Some("Save unconfirmed · Check history before retrying"),
            Color32::LIGHT_YELLOW,
        ),
    };
    let detail = [time.as_deref(), meta.origin, meta.delivery, save]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
    let mut job = text::LayoutJob::default();
    let mut part =
        |s: &str, color| job.append(s, 0., TextFormat::simple(FontId::monospace(11.), color));
    if user {
        if !detail.is_empty() {
            part(&detail, color);
            part("   /   ", MUTED);
        }
        if meta.origin.is_none() {
            part("YOU  ", PAPER);
        }
        part(&format!("{number:02}"), crate::art::SECONDARY);
    } else {
        part("VARIANT", PAPER);
        part("-", GREEN);
        part("1", PAPER);
        if !detail.is_empty() {
            part("   /   ", MUTED);
            part(&detail, color);
        }
    }
    let align = if user { Align::Max } else { Align::Min };
    ui.vertical(|ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::top_down(align), |ui| {
            ui.add(Label::new(job).wrap().halign(align).selectable(false));
        });
    });
}

pub(in crate::ui) fn totals(steps: &[Step]) -> (String, bool) {
    let mut counts = [0; 6];
    for step in steps {
        let Step::Tool(tool) = step else {
            continue;
        };
        counts[match tool.outcome {
            Outcome::Completed => 0,
            Outcome::Failed => 1,
            Outcome::Skipped => 2,
            Outcome::Cancelled => 3,
            Outcome::Unknown => 4,
            Outcome::Running => 5,
        }] += 1usize;
    }
    let labels = [
        "completed",
        "failed",
        "skipped",
        "stopped",
        "unconfirmed",
        "running",
    ];
    let summary = labels
        .into_iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|(label, n)| format!("{n} {label}"))
        .collect::<Vec<_>>()
        .join(" · ");
    (summary, counts[1] > 0)
}

fn snippet(text: &str) -> String {
    text.trim_start()
        .chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn preview(line: &Line) -> String {
    if line.omitted {
        return "Large prompt · Text unavailable".into();
    }
    let text = snippet(&line.text);
    if text.is_empty() {
        line.chips
            .first()
            .map_or_else(|| "Prompt".into(), |c| c.name.clone())
    } else {
        text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Jump {
    Prompt(usize),
    End,
}

pub(in crate::ui) struct Navigator {
    key: Id,
    current: Option<usize>,
    target: Option<Jump>,
    last: Option<usize>,
    pinned: Option<usize>,
}

impl Desktop {
    pub(in crate::ui) fn transcript_keys(&self, ui: &Ui) -> bool {
        (self.pinned || self.dock.focus == Pane::Chat)
            && ui.is_enabled()
            && self.deck.ready()
            && !self.settings.open
            && self.commands.is_none()
            && !self.menu
            && !self.tasks.open
            && !self.footer_ui.blocking()
            && !self.voice_modal_active()
            && !self.attachments.reviewing()
            && self.deck.library.edit.is_none()
            && !self.deck.deletion.active()
            && self.computer.pending.is_none()
            && self.reviews.pending.is_none()
            && !self.deck.questions.pending(&self.deck.active)
            && !self.quit_active()
            && !Popup::is_any_open(ui.ctx())
            && ui.memory(|m| m.focused().is_none() && m.top_modal_layer().is_none())
            && ui.input(|i| i.focused)
            && !ui
                .ctx()
                .plugin::<text_selection::LabelSelectionState>()
                .lock()
                .has_selection()
    }
}

fn shortcut(ui: &Ui, modifiers: Modifiers, key: Key) -> bool {
    ui.input_mut(|input| {
        input.modifiers.matches_exact(modifiers) && input.consume_key(modifiers, key)
    })
}

fn relative(prompts: &[usize], current: Option<usize>, previous: bool) -> Option<usize> {
    let index = current.and_then(|id| prompts.binary_search(&id).ok());
    match (index, previous) {
        (None, true) => prompts.last().copied(),
        (None, false) => prompts.first().copied(),
        (Some(i), true) => prompts.get(i.saturating_sub(1)).copied(),
        (Some(i), false) => prompts.get(i + 1).or(prompts.last()).copied(),
    }
}

impl Navigator {
    pub(in crate::ui) fn prepare(
        ui: &mut Ui,
        bounds: &mut Rect,
        lines: &[Line],
        pending: Option<&crate::deck::PendingTurn>,
        keys: bool,
    ) -> Self {
        let key = ui.scope_id().with("prompt-rail");
        let current = ui.data(|data| data.get_temp::<usize>(key));
        let prompts = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.user.then_some(i))
            .chain(pending.map(|_| lines.len()))
            .collect::<Vec<_>>();
        let last = prompts.last().copied();
        let mut target = None;
        if keys {
            if shortcut(ui, Modifiers::SHIFT, Key::ArrowUp) {
                target = relative(&prompts, current, true);
            } else if shortcut(ui, Modifiers::SHIFT, Key::ArrowDown) {
                target = relative(&prompts, current, false);
            } else if let Some(line) = lines
                .iter()
                .rev()
                .find(|l| !l.user && !l.omitted && !l.text.is_empty())
                && shortcut(ui, Modifiers::COMMAND | Modifiers::SHIFT, Key::C)
            {
                ui.ctx().copy_text(line.text.clone());
            }
        }
        let requested = target.or(current);
        let mut target = target.map(Jump::Prompt);
        if prompts.len() >= 2 && bounds.width() >= 274. && bounds.height() >= 278. {
            let page = trail::Page {
                lines,
                prompts: &prompts,
                pending,
            };
            target = trail::show(ui, bounds, page, requested).or(target);
        } else if prompts.len() >= 4 && bounds.width() >= 200. && bounds.height() >= 60. {
            let mut rail = *bounds;
            rail.min.x = rail.max.x - 21.;
            bounds.max.x = rail.left() - 3.;
            let mut side = crate::ui::sub(ui, rail, "prompts");
            side.spacing_mut().item_spacing.y = 1.;
            ScrollArea::vertical()
                .id_salt("rail-scroll")
                .scroll_bar_visibility(scroll_area::ScrollBarVisibility::AlwaysHidden)
                .auto_shrink([false, true])
                .show(&mut side, |ui| {
                    let page = trail::Page {
                        lines,
                        prompts: &prompts,
                        pending,
                    };
                    for (i, &index) in prompts.iter().enumerate() {
                        let (rect, hit) = ui.allocate_exact_size(vec2(21., 17.), Sense::click());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let active = Some(index) == current;
                        let hover = hit.hovered();
                        let size = vec2(if active || hover { 16. } else { 9. }, 2.);
                        let color = if active {
                            GREEN
                        } else if hover {
                            PAPER
                        } else {
                            MUTED
                        };
                        ui.painter().rect_filled(
                            Rect::from_center_size(rect.center(), size),
                            0.,
                            color,
                        );
                        let text = format!("Prompt {} · {}", i + 1, page.caption(i));
                        hit.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, ui.is_enabled(), &text)
                        });
                        if hit
                            .on_hover_text(text)
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            target = Some(Jump::Prompt(index));
                        }
                    }
                });
        }
        Self {
            key,
            current: None,
            target,
            last,
            pinned: ui.data(|d| d.get_temp(key.with("chosen"))),
        }
    }

    pub(in crate::ui) fn prompt(&mut self, ui: &Ui, index: usize) {
        if self.target == Some(Jump::Prompt(index)) {
            ui.scroll_to_cursor_animation(Some(Align::Min), style::ScrollAnimation::none());
        }
        if self.current.is_none() || ui.next_widget_position().y <= ui.clip_rect().top() + 20. {
            self.current = Some(index);
        }
    }

    pub(in crate::ui) fn end(&self, ui: &Ui) {
        if self.target == Some(Jump::End) {
            ui.scroll_to_cursor_animation(Some(Align::Max), style::ScrollAnimation::none());
        }
    }

    pub(in crate::ui) fn finish(self, ui: &Ui, output: &scroll_area::ScrollAreaOutput<()>) {
        let offset = output.state.clamped_offset().y;
        let bottom = (output.content_size.y - output.inner_rect.height()).max(0.);
        let tail = offset >= bottom - 1.;
        let chosen = self.key.with("chosen");
        // A jump near the end can hit the scroll limit before its prompt
        // reaches the top. Keep that selection until the reader scrolls.
        let selection = match self.target {
            Some(Jump::End) => None,
            Some(Jump::Prompt(index)) => Some(index),
            None if tail && self.last == ui.data(|d| d.get_temp(self.key.with("last"))) => {
                self.pinned
            }
            None => None,
        };
        ui.data_mut(|d| {
            if let Some(last) = self.last {
                d.insert_temp(self.key.with("last"), last);
            }
            if let Some(index) = selection {
                d.insert_temp(chosen, index);
            } else {
                d.remove::<usize>(chosen);
            }
        });
        let at_end = tail || self.target == Some(Jump::End);
        if let Some(index) = selection.or(if at_end { self.last } else { self.current }) {
            let changed = ui.data_mut(|data| {
                let old = data.get_temp::<usize>(self.key);
                data.insert_temp(self.key, index);
                old != Some(index)
            });
            if changed {
                ui.ctx().request_repaint();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::ToolStep;

    #[test]
    fn jump_holds_the_prompt_while_the_tail_grows_and_shortcuts_respect_guards() {
        let ctx = Context::default();
        let lines = (0..10)
            .map(|i| Line {
                user: i % 2 == 0,
                text: format!("message {i}"),
                ..Line::default()
            })
            .collect::<Vec<_>>();
        let draw = |key: Option<Key>, keys: bool, stream: f32| {
            let modifiers = match key {
                Some(Key::C) => Modifiers::COMMAND | Modifiers::SHIFT,
                Some(_) => Modifiers::SHIFT,
                None => Modifiers::NONE,
            };
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360., 160.))),
                events: std::iter::once(Event::ModifiersChanged(modifiers))
                    .chain(key.into_iter().flat_map(|key| {
                        [true, false].map(move |pressed| Event::Key {
                            key,
                            physical_key: None,
                            modifiers,
                            pressed,
                            repeat: false,
                        })
                    }))
                    .collect(),
                ..Default::default()
            };
            let mut offset = 0.;
            let mut out = ctx.run_ui(input, |ui| {
                let mut bounds = ui.available_rect_before_wrap();
                let mut nav = Navigator::prepare(ui, &mut bounds, &lines, None, keys);
                let mut body = crate::ui::sub(ui, bounds, "body");
                let content = ScrollArea::vertical()
                    .animated(false)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(&mut body, |ui| {
                        for (index, line) in lines.iter().enumerate() {
                            if line.user {
                                nav.prompt(ui, index);
                            }
                            ui.add_space(120.);
                        }
                        ui.add_space(stream);
                    });
                offset = content.state.clamped_offset().y;
                nav.finish(ui, &content);
            });
            out.textures_delta.clear();
            (offset, out.platform_output.commands)
        };
        draw(None, true, 0.);
        let bottom = draw(None, true, 0.).0;
        assert!(bottom > 900.);
        assert_eq!(draw(Some(Key::ArrowUp), false, 0.).0, bottom);
        for _ in 0..3 {
            draw(Some(Key::ArrowUp), true, 0.);
            draw(None, true, 0.);
        }
        let second = draw(None, true, 0.).0;
        assert!((220.0..270.0).contains(&second), "offset {second}");
        assert_eq!(draw(None, true, 460.).0, second);
        assert!(draw(Some(Key::C), false, 460.).1.is_empty());
        assert_eq!(
            draw(Some(Key::C), true, 460.).1,
            [OutputCommand::CopyText("message 9".into())]
        );
    }

    #[test]
    fn result_summary_distinguishes_failed_skipped_and_unconfirmed() {
        let steps = [
            Outcome::Completed,
            Outcome::Failed,
            Outcome::Skipped,
            Outcome::Unknown,
            Outcome::Failed,
        ]
        .into_iter()
        .map(|outcome| {
            Step::Tool(ToolStep {
                id: "x".into(),
                name: "Tool".into(),
                outcome,
                duration: None,
                preview: String::new(),
            })
        })
        .collect::<Vec<_>>();
        assert_eq!(
            totals(&steps),
            (
                "1 completed · 2 failed · 1 skipped · 1 unconfirmed".into(),
                true
            )
        );
        assert_eq!(totals(&[]), (String::new(), false));
    }

    #[test]
    fn prompt_jumps_use_displayed_indices_without_exposing_omitted_body() {
        let prompts = [1, 3, 4, 6, 8];
        assert_eq!(relative(&prompts, Some(4), true), Some(3));
        assert_eq!(relative(&prompts, Some(3), false), Some(4));
        assert_eq!(relative(&prompts, Some(1), true), Some(1));
        assert_eq!(relative(&[], None, false), None);
        let mut row = Line {
            text: "東京 📝\n".repeat(200),
            user: true,
            ..Line::default()
        };
        assert_eq!(preview(&row).chars().count(), 120);
        row.omitted = true;
        assert!(!preview(&row).contains("東京"));
    }
}
