//! A bounded window onto the displayed history page. All navigation is local.
//! Changing the page or chat also changes our egui scope.
use super::*;
use crate::art::{INK, SECONDARY, ridge};
use crate::deck::PendingTurn;
use crate::ui::settings;
use crate::widgets::fit_font;

pub(super) struct Page<'a> {
    pub lines: &'a [Line],
    pub prompts: &'a [usize],
    pub pending: Option<&'a PendingTurn>,
}

impl Page<'_> {
    pub(super) fn caption(&self, i: usize) -> String {
        if let Some(line) = self.lines.get(self.prompts[i]) {
            return preview(line);
        }
        let Some(turn) = self.pending else {
            return String::new();
        };
        let text = snippet(turn.display_text());
        if text.is_empty() {
            turn.chips
                .first()
                .map_or_else(|| "Prompt".into(), |c| c.name.clone())
        } else {
            text
        }
    }

    fn calls(&self, i: usize) -> usize {
        let only_tools = |step: &&Step| matches!(step, Step::Tool(_));
        let start = self.prompts[i];
        if start == self.lines.len() {
            return self
                .pending
                .map_or(0, |p| p.steps.iter().filter(only_tools).count());
        }
        let end = self.prompts.get(i + 1).copied().unwrap_or(self.lines.len());
        self.lines[start..end]
            .iter()
            .filter(|line| !line.omitted)
            .flat_map(|line| &line.steps)
            .filter(only_tools)
            .count()
    }
}

fn segment(index: usize, len: usize, width: f32) -> std::ops::Range<usize> {
    let capacity = (width / 54.).floor().clamp(3., 12.) as usize;
    let per_group = len.div_ceil(len.div_ceil(capacity));
    let start = (index / per_group) * per_group;
    start..(start + per_group).min(len)
}

fn button(ui: &Ui, rect: Rect, label: &str, enabled: bool, title: &str) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let hit = ui.interact(rect, ui.scope_id().with(title), sense);
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled && hit.enabled(), title));
    let hot = enabled && (hit.hovered() || hit.has_focus());
    if hot {
        ui.painter().rect_filled(rect, 0., EDGE);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::monospace(12.),
        if hot {
            PAPER
        } else if enabled {
            SECONDARY
        } else {
            Color32::from_gray(89)
        },
    );
    if !enabled {
        return false;
    }
    hit.on_hover_text(title)
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
}

fn lift(ui: &Ui, number: usize, count: usize, pending: bool) -> f32 {
    let id = ui.scope_id().with("summit hop");
    let (now, focused) = ui.input(|i| (i.time, i.focused));
    let pos = (number, count, pending);
    let enabled = focused && !settings::reduced_motion(ui.ctx());
    let time = ui.data_mut(|d| {
        let last = d.get_temp_mut_or_insert_with(id, || (pos, now - 1.));
        if last.0 != pos {
            *last = (pos, now);
        }
        if !enabled {
            last.1 = now - 1.;
        }
        ((now - last.1) / 0.26).clamp(0., 1.) as f32
    });
    if time >= 1. {
        return 0.;
    }
    ui.ctx().request_repaint_after(Duration::from_millis(25));
    (4. * (std::f32::consts::PI * time).sin()).round()
}

fn landscape(ui: &Ui, area: Rect, page: &Page<'_>, selected: usize) -> Option<usize> {
    let group = segment(selected, page.prompts.len(), area.width());
    let calls = group.clone().map(|i| page.calls(i)).collect::<Vec<_>>();
    let pitch = area.width() / group.len() as f32;
    let view = Rect::from_min_max(area.min, area.max - vec2(0., 22.));
    ridge::trail(ui, view, &calls);
    let p = ui.painter_at(area);
    let mut target = None;
    for (column, i) in group.enumerate() {
        let rect = Rect::from_min_size(
            area.min + vec2(column as f32 * pitch, 0.),
            vec2(pitch, area.height()),
        );
        let hit = ui.interact(
            rect,
            ui.scope_id().with(("summit", page.prompts[i])),
            Sense::click(),
        );
        let active = i == selected;
        let hot = hit.hovered() || hit.has_focus();
        let n = calls[column];
        let units = if n == 1 { "tool call" } else { "tool calls" };
        let title = format!("Prompt {} · {n} {units} · {}", i + 1, page.caption(i));
        hit.widget_info(|| WidgetInfo::selected(Role::Button, hit.enabled(), active, &title));
        if hit
            .on_hover_text(title)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            target = Some(i);
        }
        let x = rect.center().x;
        let y = view.top() + ridge::summit(n) * view.height();
        let number = Rect::from_center_size(pos2(x, view.bottom() + 9.), vec2(34., 18.));
        if active {
            p.vline(x, y..=number.top(), (1., GREEN));
            let running = page.pending.is_some() && i + 1 == page.prompts.len();
            ridge::marker(&p, pos2(x, y - lift(ui, i, page.prompts.len(), running)));
            p.rect_filled(number, 0., GREEN);
        } else {
            let bottom = number.top() - 1.;
            let mut dy = y;
            while dy < bottom {
                p.vline(
                    x,
                    dy..=(dy + 2.).min(bottom),
                    (1., if hot { PAPER } else { Color32::from_gray(100) }),
                );
                dy += 5.;
            }
            let pin = Rect::from_center_size(pos2(x, y - 3.), Vec2::splat(6.));
            p.rect_filled(pin.expand(1.), 0., INK);
            p.rect_filled(pin, 0., if hot { GREEN } else { PAPER });
            if hot {
                p.rect_filled(number, 0., EDGE);
            }
        }
        p.text(
            number.center(),
            Align2::CENTER_CENTER,
            format!("{:02}", i + 1),
            FontId::monospace(11.),
            if active {
                INK
            } else if hot {
                PAPER
            } else {
                SECONDARY
            },
        );
    }
    target
}

pub(super) fn show(
    ui: &Ui,
    bounds: &mut Rect,
    page: Page<'_>,
    current: Option<usize>,
) -> Option<Jump> {
    let len = page.prompts.len();
    let selected = current
        .and_then(|index| page.prompts.binary_search(&index).ok())
        .unwrap_or(len - 1);
    let key = ui.scope_id().with("expanded history");
    let mut open = ui
        .data(|d| d.get_temp::<bool>(key))
        .unwrap_or(bounds.height() >= 470. && bounds.width() >= 400. && len >= 3);
    let width = bounds.width().min(760.);
    let row = Rect::from_center_size(bounds.center_top() + vec2(0., 15.), vec2(width, 30.));
    let toggle = Rect::from_min_size(row.min, vec2(101., 30.));
    let hit = ui
        .interact(toggle, key, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    hit.widget_info(|| {
        WidgetInfo::selected(Role::Button, hit.enabled(), open, "Ridgeline history")
    });
    ui.ctx()
        .accesskit_node_builder(hit.id, |node| node.set_expanded(open));
    let hot = hit.hovered() || hit.has_focus();
    if hit
        .on_hover_text("Each peak is a prompt. More tool calls raise the peak.")
        .clicked()
    {
        open = !open;
        ui.data_mut(|d| d.insert_temp(key, open));
    }
    let p = ui.painter();
    let color = if hot { PAPER } else { SECONDARY };
    let at = row.left_center() + vec2(10., 0.);
    let sign = if open { 1. } else { -1. };
    for side in [-1., 1.] {
        p.line_segment(
            [at + vec2(4. * side, -2. * sign), at + vec2(0., 2. * sign)],
            (1.3, color),
        );
    }
    p.text(
        at + vec2(13., 0.),
        Align2::LEFT_CENTER,
        "RIDGELINE",
        FontId::monospace(11.5),
        color,
    );
    let counter = format!("{:02} / {len:02}", selected + 1);
    p.text(
        row.left_center() + vec2(98., 0.),
        Align2::LEFT_CENTER,
        counter,
        FontId::monospace(11.),
        GREEN,
    );
    let end = row.right();
    let spot = |x, w| Rect::from_min_size(pos2(end - x, row.top() + 1.), vec2(w, 28.));
    let mut jump = None;
    if button(
        ui,
        spot(102., 28.),
        "<",
        selected > 0,
        "Previous prompt · Shift+Up",
    ) {
        jump = Some(selected.saturating_sub(1));
    }
    if button(
        ui,
        spot(74., 28.),
        ">",
        selected + 1 < len,
        "Next prompt · Shift+Down",
    ) {
        jump = Some(selected + 1);
    }
    if button(
        ui,
        spot(46., 46.),
        "End",
        true,
        "Jump to the bottom of this page",
    ) {
        jump = Some(len);
    }
    if width > 352. {
        let text = Rect::from_min_max(row.min + vec2(185., 0.), row.max - vec2(112., 0.));
        fit_font(
            p,
            text,
            &page.caption(selected),
            FontId::proportional(12.),
            MUTED,
        );
    }
    bounds.min.y = row.bottom() + 2.;
    if open {
        let height = (bounds.height() * 0.23).clamp(108., 151.);
        let landscape_rect = Rect::from_min_size(row.left_bottom(), vec2(width, height));
        jump = landscape(ui, landscape_rect, &page, selected).or(jump);
        bounds.min.y = landscape_rect.bottom() + 4.;
    }
    p.hline(row.x_range(), bounds.top() - 1., (1., EDGE));
    jump.map(|i| page.prompts.get(i).copied().map_or(Jump::End, Jump::Prompt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::ToolStep;

    #[test]
    fn peak_selection_folding_and_end_follow_the_real_scroll_position() {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let lines = (0..12)
            .map(|i| Line {
                user: i % 2 == 0,
                text: format!("Prompt {i}"),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let draw = |click: Option<Pos2>| {
            let mut raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(650., 540.))),
                ..Default::default()
            };
            if let Some(pos) = click {
                raw.events.push(Event::PointerMoved(pos));
                for pressed in [true, false] {
                    raw.events.push(Event::PointerButton {
                        pos,
                        pressed,
                        button: PointerButton::Primary,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            let mut result = (0., 0., None);
            let mut out = ctx.run_ui(raw, |ui| {
                let mut bounds = ui.available_rect_before_wrap();
                let mut nav = Navigator::prepare(ui, &mut bounds, &lines, None, false);
                let key = nav.key;
                let mut area = crate::ui::sub(ui, bounds, "messages");
                let response = ScrollArea::vertical()
                    .animated(false)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(&mut area, |ui| {
                        for (index, line) in lines.iter().enumerate() {
                            if line.user {
                                nav.prompt(ui, index);
                            }
                            ui.add_space(125.);
                        }
                        nav.end(ui);
                    });
                nav.finish(ui, &response);
                result = (
                    bounds.top(),
                    response.state.clamped_offset().y,
                    ui.data(|d| d.get_temp::<usize>(key)),
                );
            });
            assert!(out.platform_output.commands.is_empty());
            out.textures_delta.clear();
            result
        };
        draw(None);
        let (top, bottom, last) = draw(None);
        assert!(top > 130. && bottom > 1000.);
        assert_eq!(last, Some(10));
        draw(Some(pos2(161., 85.)));
        let (_, offset, selected) = draw(None);
        assert_eq!(selected, Some(2));
        assert!((240. ..270.).contains(&offset), "{offset}");
        draw(Some(pos2(39., 16.)));
        assert!(draw(None).0 < 50.);
        draw(Some(pos2(39., 16.)));
        assert_eq!(draw(None).0, top);
        draw(Some(pos2(625., 16.)));
        let (_, end, selected) = draw(None);
        assert!((end - bottom).abs() < 1.);
        assert_eq!(selected, last);
    }

    #[test]
    fn page_window_covers_every_prompt_even_at_narrow_widths() {
        for len in 2..=601 {
            for width in [262., 420., 760.] {
                let mut start = 0;
                while start < len {
                    let group = segment(start, len, width);
                    assert!(group.len() <= 12 && group.start == start && group.end <= len);
                    assert_eq!(segment(group.end - 1, len, width), group);
                    start = group.end;
                }
            }
        }
    }

    #[test]
    fn pins_count_only_displayed_tool_steps_and_use_sanitized_pending_text() {
        let tool = Step::Tool(ToolStep {
            id: "id".into(),
            name: "Python".into(),
            outcome: Outcome::Completed,
            duration: Some(360),
            preview: String::new(),
        });
        let mut lines = vec![Line::default(); 5];
        lines[1].steps.push(tool.clone());
        lines[2].user = true;
        lines[3].user = true;
        lines[4].steps.push(tool.clone());
        lines[4].omitted = true;
        let pending = PendingTurn {
            text: "/system-status hidden".into(),
            steps: vec![tool],
            ..Default::default()
        };
        let page = Page {
            lines: &lines,
            prompts: &[0, 2, 3, 5],
            pending: Some(&pending),
        };
        assert_eq!([0, 1, 2, 3].map(|i| page.calls(i)), [1, 0, 0, 1]);
        assert_eq!(page.caption(3), "/system-status [arguments omitted]");
    }
}
