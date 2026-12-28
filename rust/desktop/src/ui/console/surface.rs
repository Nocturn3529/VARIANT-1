use super::*;
use crate::console::screen::{Color, Screen, Style};
use eframe::egui::text::LayoutJob;

fn palette(index: u8) -> Color32 {
    const BASE: [[u8; 3]; 16] = [
        [24, 24, 26],
        [232, 93, 102],
        [142, 205, 105],
        [226, 185, 104],
        [107, 153, 241],
        [190, 125, 223],
        [92, 195, 206],
        [208, 212, 217],
        [126, 134, 145],
        [255, 132, 139],
        [177, 236, 127],
        [254, 217, 133],
        [135, 185, 255],
        [222, 161, 255],
        [136, 226, 234],
        [255, 255, 255],
    ];
    match index {
        0..=15 => {
            let [r, g, b] = BASE[usize::from(index)];
            Color32::from_rgb(r, g, b)
        }
        16..=231 => {
            let i = index - 16;
            let level = |n| if n == 0 { 0 } else { 55 + n * 40 };
            Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        _ => Color32::from_gray(8 + 10 * (index - 232)),
    }
}

fn color(value: Color, default: Color32) -> Color32 {
    match value {
        Color::Default => default,
        Color::Index(n) => palette(n),
        Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn colors(style: Style, reverse: bool) -> (Color32, Color32) {
    let mut fg = color(style.fg, SECONDARY);
    let bg = color(style.bg, INK);
    if style.dim {
        fg = fg.gamma_multiply(0.65);
    }
    if style.reverse != reverse {
        (bg, fg)
    } else {
        (fg, bg)
    }
}

fn glyph(p: &Painter, r: Rect, font: &FontId, style: Style, text: String, ink: Color32) {
    let job = LayoutJob::single_section(
        text,
        TextFormat {
            font_id: font.clone(),
            color: ink,
            italics: style.italic,
            ..Default::default()
        },
    );
    let glyph = p.layout_job(job);
    let pos = pos2(r.left(), r.center().y - glyph.size().y * 0.5);
    if style.bold {
        p.galley(pos + vec2(0.5, 0.), glyph.clone(), ink);
    }
    p.galley(pos, glyph, ink);
}

fn paint(
    ui: &Ui,
    canvas: Rect,
    step: Vec2,
    screen: &Screen,
    direct: &crate::console::Direct,
    search: Option<&crate::console::search::Search>,
    font: &FontId,
) {
    let clip = ui.clip_rect().intersect(canvas);
    let visible = clip.translate(-canvas.min.to_vec2());
    let start = (visible.top() / step.y).floor() as usize;
    let end = ((visible.bottom() / step.y).ceil() as usize).min(screen.rows());
    let left = ((visible.left() / step.x).floor() as usize).saturating_sub(1);
    let right = ((visible.right() / step.x).ceil() as usize).min(screen.columns());
    let p = ui.painter();
    let cursor = screen.cursor();
    let selection = direct.selection.map(|[a, b]| a.min(b)..=a.max(b));
    for y in start..end {
        let Some(row) = screen.line(y) else { continue };
        for x in left..right {
            let cell = row.cells.get(x);
            let width = cell.map_or(1, |c| c.width);
            if width == 0 {
                continue;
            }
            let style = cell.map_or(row.blank, |c| c.style);
            let (mut fg, mut bg) = colors(style, screen.reverse);
            let pos = canvas.min + vec2(x as f32 * step.x, y as f32 * step.y);
            let rect = Rect::from_min_size(pos, vec2(step.x * f32::from(width), step.y));
            if let Some(active) = search.and_then(|s| s.highlight((y, x))) {
                fg = if active { INK } else { PAPER };
                bg = find::highlight(active);
            }
            if selection.as_ref().is_some_and(|range| {
                range.contains(&(y, x)) || width == 2 && range.contains(&(y, x + 1))
            }) {
                fg = PAPER;
                bg = Color32::from_rgb(50, 77, 106);
            }
            if bg != INK {
                p.rect_filled(rect, 0., bg);
            }
            if cursor == Some((x, y)) || (width == 2 && cursor == Some((x + 1, y))) {
                if !direct.focused {
                    p.rect_stroke(rect, 0., (1., MUTED), StrokeKind::Inside);
                } else {
                    match screen.shape {
                        3 | 4 => {
                            p.hline(rect.x_range(), rect.bottom() - 1., (2., PAPER));
                        }
                        5 | 6 => {
                            p.vline(rect.left() + 1., rect.y_range(), (2., PAPER));
                        }
                        _ => {
                            p.rect_filled(rect, 0., PAPER);
                            fg = INK;
                        }
                    }
                }
            }
            if style.hidden {
                continue;
            }
            if let Some(cell) = cell
                && cell.ch != ' '
            {
                let mut text = String::new();
                cell.text(&mut text);
                glyph(p, rect, font, style, text, fg);
            }
            if style.underline {
                p.hline(rect.x_range(), rect.bottom() - 1., (1., fg));
            }
            if style.strike {
                p.hline(rect.x_range(), rect.center().y, (1., fg));
            }
        }
    }
}

fn cell_size(ui: &Ui, font: &FontId) -> Vec2 {
    let measure = ui
        .painter()
        .layout_no_wrap("M".into(), font.clone(), PAPER)
        .size();
    vec2(measure.x.max(6.), (measure.y + 2.).ceil().max(15.))
}

fn grid_fit(bounds: Vec2, step: Vec2, lines: usize, bar: f32) -> Option<Dimensions> {
    if !bounds.is_finite() || !step.is_finite() || step.x <= 0. || step.y <= 0. {
        return None;
    }
    let rows = ((bounds.y / step.y).floor() as u16).min(500);
    let width = bounds.x - if lines > usize::from(rows) { bar } else { 0. };
    let cols = ((width / step.x).floor() as u16).min(1000);
    (rows >= 1 && cols >= 2).then_some(Dimensions { cols, rows })
}

pub(super) fn fit(ui: &Ui, bounds: Rect, screen: &Screen) -> Option<Dimensions> {
    grid_fit(
        bounds.intersect(ui.clip_rect()).size(),
        cell_size(ui, &FontId::monospace(12.)),
        if screen.alternate_screen() {
            0
        } else {
            screen.rows()
        },
        ui.spacing().scroll.allocated_width(),
    )
}

pub(super) fn show(ui: &mut Ui, console: &mut Console, deck: &Deck, manager: &mut Manager) {
    let Some(id) = keys::screen_id(console, deck) else {
        return;
    };
    let live = console.can_type()
        && !console.confirming()
        && console.output.search.is_none()
        && ui.is_enabled();
    let jump = console.output.search.as_mut().and_then(|s| s.take_jump());
    let latest = std::mem::take(&mut console.output.jump_bottom);
    let Some(screen) = console.output.screen.as_ref() else {
        return;
    };
    let direct = &mut console.direct;
    let font = FontId::monospace(12.);
    let step = cell_size(ui, &font);
    let dims = vec2(
        step.x * screen.columns() as f32,
        step.y * screen.rows() as f32,
    );
    let bounds = ui.max_rect();
    ui.painter().rect_filled(bounds, 0., INK);
    ScrollArea::both()
        .id_salt(("terminal screen", id, screen.alternate_screen()))
        .auto_shrink([false, false])
        .stick_to_bottom(!screen.alternate_screen() && console.output.search.is_none())
        .show_viewport(ui, |ui, view| {
            let canvas = ui.allocate_space(dims.max(view.size())).1;
            if latest {
                ui.scroll_to_rect(
                    Rect::from_min_size(canvas.left_bottom() - vec2(0., step.y), step),
                    Some(Align::BOTTOM),
                );
            } else if let Some((y, x)) = jump {
                ui.scroll_to_rect(
                    Rect::from_min_size(
                        canvas.min + vec2(x as f32 * step.x, y as f32 * step.y),
                        step,
                    ),
                    Some(Align::Center),
                );
            }
            let hit = ui.interact(
                canvas.intersect(ui.clip_rect()),
                id,
                Sense::click_and_drag(),
            );
            hit.widget_info(|| {
                WidgetInfo::labeled(Role::MultilineTextInput, hit.enabled(), "Terminal screen")
            });
            manager.watch("Terminal screen", &hit);
            let cell_at = |pos: Pos2| {
                let offset = pos - canvas.min;
                (
                    (offset.y / step.y).floor().max(0.) as usize,
                    (offset.x / step.x).floor().max(0.) as usize,
                )
            };
            if hit.clicked() || hit.drag_started() {
                hit.request_focus();
                direct.focused = live;
                direct.selection = None;
                ui.ctx().request_repaint();
            }
            if hit.dragged()
                && let Some((a, b)) =
                    ui.input(|i| i.pointer.press_origin().zip(i.pointer.interact_pos()))
            {
                let clamp = |(y, x): (usize, usize)| {
                    (y.min(screen.rows() - 1), x.min(screen.columns() - 1))
                };
                direct.selection = Some([clamp(cell_at(a)), clamp(cell_at(b))]);
            }
            if !ui.is_enabled() {
                direct.reset();
            } else if !hit.has_focus() {
                direct.blur();
            } else if !live
                && let Some([a, b]) = direct.selection
                && ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Copy)))
            {
                let text = screen.selection(a, b);
                if !text.is_empty() {
                    ui.ctx().copy_text(text);
                }
            }
            if live && direct.focused {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        id,
                        EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: true,
                        },
                    )
                });
                let cursor = screen.cursor();
                let last = id.with("cursor");
                let changed = ui.data_mut(|data| {
                    let old = data.get_temp::<(usize, usize)>(last);
                    if let Some(pos) = cursor {
                        data.insert_temp(last, pos);
                    }
                    old != cursor
                });
                if let Some((x, y)) = cursor {
                    let rect = Rect::from_min_size(
                        canvas.min + vec2(x as f32 * step.x, y as f32 * step.y),
                        step,
                    );
                    if changed && direct.selection.is_none() && !ui.clip_rect().contains_rect(rect)
                    {
                        ui.scroll_to_rect(rect, None);
                    }
                    ui.output_mut(|o| {
                        o.ime = Some(output::IMEOutput {
                            purpose: IMEPurpose::Normal,
                            rect: bounds,
                            cursor_rect: rect,
                            should_interrupt_composition: false,
                        })
                    });
                }
            }
            paint(
                ui,
                canvas,
                step,
                screen,
                direct,
                console.output.search.as_ref(),
                &font,
            );
            hit.on_hover_cursor(CursorIcon::Text);
        });
}

pub(super) fn watch(ui: &mut Ui, screen: &Screen) {
    let font = FontId::monospace(12.);
    let step = cell_size(ui, &font);
    let dims = vec2(
        step.x * screen.columns() as f32,
        step.y * screen.rows() as f32,
    );
    ui.painter().rect_filled(ui.max_rect(), 0., INK);
    ScrollArea::both()
        .auto_shrink([false, false])
        .stick_to_bottom(!screen.alternate_screen())
        .show_viewport(ui, |ui, view| {
            let canvas = ui.allocate_space(dims.max(view.size())).1;
            paint(
                ui,
                canvas,
                step,
                screen,
                &crate::console::Direct::default(),
                None,
                &font,
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_counts_complete_cells_and_reserves_only_the_needed_scrollbar() {
        let step = vec2(7.5, 17.);
        let full = vec2(600., 340.);
        assert_eq!(
            grid_fit(full, step, 20, 10.),
            Some(Dimensions { cols: 80, rows: 20 })
        );
        assert_eq!(
            grid_fit(full, step, 21, 10.),
            Some(Dimensions { cols: 78, rows: 20 })
        );
        assert_eq!(
            grid_fit(vec2(299., 339.), step, 21, 0.),
            Some(Dimensions { cols: 39, rows: 19 })
        );
        assert_eq!(
            grid_fit(vec2(10_000., 20_000.), step, 0, 0.),
            Some(Dimensions {
                cols: 1000,
                rows: 500
            })
        );
        for tiny in [
            vec2(14., 17.),
            vec2(15., 16.),
            Vec2::ZERO,
            Vec2::splat(f32::NAN),
        ] {
            assert!(grid_fit(tiny, step, 0, 0.).is_none());
        }
    }

    #[test]
    fn palette_inversion_and_truecolor_preserve_declared_cell_attributes() {
        assert_eq!(palette(16), Color32::BLACK);
        assert_eq!(palette(231), Color32::WHITE);
        assert_eq!(palette(232), Color32::from_gray(8));
        assert_eq!(palette(255), Color32::from_gray(238));
        let style = Style {
            fg: Color::Rgb(140, 160, 180),
            bg: Color::Index(196),
            reverse: true,
            ..Default::default()
        };
        assert_eq!(
            colors(style, false),
            (Color32::RED, Color32::from_rgb(140, 160, 180))
        );
        assert_eq!(
            colors(style, true),
            (Color32::from_rgb(140, 160, 180), Color32::RED)
        );
    }
}
