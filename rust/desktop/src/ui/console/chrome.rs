use super::*;
use crate::console::{Entry, Key as SessionKey};

const SIZE: f32 = 24.;
const LIVE: Color32 = Color32::from_rgb(57, 255, 20);

pub(super) enum Action {
    Open,
    Split,
    Find,
    Latest,
    Resize,
    ReviewOutput,
    Clear,
    Refresh,
    Interrupt,
    ReviewStop,
}

pub(super) fn session_title(row: &Entry, index: usize) -> String {
    let kind = if row.key.kind == Kind::Terminal {
        "Terminal"
    } else {
        "Process"
    };
    let title = if row.label.is_empty() {
        kind
    } else {
        &row.label
    };
    let pid = row
        .pid
        .map_or_else(|| (index + 1).to_string(), |pid| pid.to_string());
    let mut details = format!(
        "{title} · {pid}\n{kind} · {}\n{}",
        row.state.replace('_', " "),
        row.cwd
    );
    if row.key.kind == Kind::Terminal
        && row
            .key
            .id
            .strip_prefix("term_")
            .is_some_and(|id| crate::local_models::hex(id, 32))
    {
        details.push('\n');
        details.push_str(&row.key.id);
    }
    details
}

fn session(ui: &mut Ui, row: &Entry, index: usize, current: bool, enabled: bool) -> Response {
    let r = ui.allocate_space(Vec2::splat(SIZE)).1;
    let mut button = sub(ui, r, ("terminal slot", &row.key));
    if !enabled {
        button.disable();
    }
    let hit = button.interact(r, button.make_persistent_id("select"), Sense::click());
    let p = button.painter();
    let highlight = current || hit.hovered() || hit.has_focus();
    if highlight {
        p.rect_filled(r, 0., if current { EDGE } else { RAISED });
    }
    let name = (index + 1).to_string();
    let size = if name.len() >= 3 { 9. } else { 11. };
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        name,
        FontId::monospace(size),
        if highlight { PAPER } else { MUTED },
    );
    p.circle_filled(
        r.right_bottom() - vec2(4., 4.),
        2.,
        if row.running() {
            LIVE
        } else {
            Color32::from_gray(86)
        },
    );
    let title = session_title(row, index);
    hit.widget_info(|| WidgetInfo::selected(Role::Button, hit.enabled(), current, &title));
    hit.on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(title)
}

fn rail(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &Console,
    enabled: bool,
) -> (Option<SessionKey>, bool) {
    let mut choice = None;
    let mut new = false;
    let selected = console.selected().map(|row| &row.key);
    ui.spacing_mut().item_spacing.y = 2.;
    ScrollArea::vertical()
        .id_salt("terminal sessions")
        .show(ui, |ui| {
            for (index, row) in console.rows.iter().enumerate() {
                let hit = session(
                    ui,
                    row,
                    index,
                    selected == Some(&row.key),
                    !console.writing(),
                );
                if console.watch.as_ref().is_some_and(|w| w.key == row.key) {
                    ui.painter().rect_stroke(
                        hit.rect.shrink(1.),
                        1.,
                        (1., SECONDARY),
                        StrokeKind::Inside,
                    );
                }
                manager.watch(&format!("Session {index}"), &hit);
                if hit.clicked() {
                    choice = Some(row.key.clone());
                }
            }
            if console.controls() {
                let rect = ui.allocate_space(Vec2::splat(SIZE)).1;
                let mut add = sub(ui, rect, "new terminal");
                if !enabled {
                    add.disable();
                }
                let hit = tool(&mut add, "New terminal", rect, Icon::Plus, false);
                manager.watch("New terminal", &hit);
                new = hit.clicked();
            }
        });
    (choice, new)
}

fn location(ui: &Ui, r: Rect, row: &Entry) {
    let p = ui.painter();
    let mode = match row.mode {
        Mode::Pty => "PTY",
        Mode::Pipes => "Pipes",
        Mode::Process => "Process",
    };
    let state = if let Some(code) = row.code {
        format!("Exit {code}")
    } else if row.running() {
        mode.to_owned()
    } else {
        row.state.replace('_', " ")
    };
    let info = format!("{mode} · {}\n{}", row.state.replace('_', " "), row.cwd);
    let label = p.layout_no_wrap(state, FontId::monospace(11.), SECONDARY);
    let show = r.width() >= label.size().x + 32.;
    let dot = r.right_center() - vec2(if show { label.size().x + 8. } else { 5. }, 0.);
    if show {
        p.galley(
            r.right_center() - label.size() * vec2(1., 0.5),
            label,
            SECONDARY,
        );
    }
    p.circle_filled(dot, 2.5, if row.running() { LIVE } else { MUTED });
    let path = Rect::from_min_max(r.min, pos2(dot.x - 8., r.bottom()));
    let name = if path.width() < 180. {
        std::path::Path::new(&row.cwd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&row.cwd)
    } else {
        &row.cwd
    };
    fit_font(p, path, name, FontId::monospace(11.5), MUTED);
    ui.interact(
        r,
        ui.make_persistent_id("terminal location"),
        Sense::hover(),
    )
    .on_hover_text(info);
}

fn controls(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &Console,
    active: bool,
    enabled: bool,
) -> Option<Action> {
    let area = ui.max_rect();
    let r = area.with_min_y(area.bottom() - 30.);
    let mut action = None;
    let entry = console.selected().filter(|_| active && console.ready());
    let mut buttons = sub(ui, area, ("terminal controls", entry.map(|e| &e.key)));
    if !enabled {
        buttons.disable();
    }
    let mut edge = r.right() - 3.;
    let mut slot = |width: f32| {
        let pos = pos2(edge - width * 0.5, r.center().y);
        edge -= width + 1.;
        Rect::from_center_size(pos, vec2(width, SIZE))
    };
    let running = entry.filter(|row| console.controls() && row.running() && !console.confirming());
    if let Some(row) = running {
        let title = if row.key.kind == Kind::Terminal {
            "Close terminal…"
        } else {
            "Stop process…"
        };
        let stop = tool(&mut buttons, title, slot(26.), Icon::Close, false);
        manager.watch("Review terminal stop", &stop);
        if stop.clicked() {
            action = Some(Action::ReviewStop);
        }
    }
    let refresh = tool(
        &mut buttons,
        "Refresh terminals",
        slot(26.),
        Icon::Refresh,
        false,
    );
    manager.watch("Refresh terminals", &refresh);
    if refresh.clicked() {
        action = Some(Action::Refresh);
    }
    if running.is_some() {
        if let Some(size) = console.dimensions() {
            let resize = tool(
                &mut buttons,
                "Resize terminal…",
                slot(26.),
                Icon::Resize,
                false,
            )
            .on_hover_text(format!("{} columns × {} rows", size.cols, size.rows));
            manager.watch("Review terminal size", &resize);
            if resize.clicked() {
                action = Some(Action::Resize);
            }
        }
        let interrupt = buttons
            .place(
                slot(26.),
                Button::new(RichText::new("^C").monospace().size(12.).color(SECONDARY))
                    .frame(false),
            )
            .on_hover_text("Interrupt · Send Ctrl+C to the running program");
        manager.watch("Interrupt terminal", &interrupt);
        if interrupt.clicked() {
            action = Some(Action::Interrupt);
        }
    }
    if entry.is_some() && console.local_terminal() {
        let title = if console.has_selection() {
            "Review selection for this chat’s draft"
        } else {
            "Review recent output for this chat’s draft"
        };
        let draft = buttons
            .place(
                slot(54.),
                Button::new(RichText::new("Draft…").size(12.)).frame(false),
            )
            .on_hover_text(title);
        manager.watch("Review terminal output", &draft);
        let clear = buttons
            .place(
                slot(44.),
                Button::new(RichText::new("Clear").size(12.)).frame(false),
            )
            .on_hover_text("Clear local scrollback only. Saved output is unchanged.");
        manager.watch("Clear terminal scrollback", &clear);
        if draft.clicked() {
            action = Some(Action::ReviewOutput);
        } else if clear.clicked() {
            action = Some(Action::Clear);
        }
    }
    let mut location_bar = r.with_max_x(edge);
    if area.height() > 30. {
        location_bar = area.with_max_y(r.top());
    }
    if entry.is_some() {
        let bottom = Rect::from_center_size(
            location_bar.right_center() - vec2(16., 0.),
            Vec2::splat(SIZE),
        );
        let find = bottom.translate(vec2(-27., 0.));
        let split = find.translate(vec2(-27., 0.));
        let watching = console.watch.is_some();
        let hit = tool(
            &mut buttons,
            if watching {
                "Close split without stopping the session"
            } else {
                "Split terminal…"
            },
            split,
            Icon::Layout,
            watching,
        );
        manager.watch("Split terminal", &hit);
        if hit.clicked() {
            action = Some(Action::Split);
        }
        let hit = tool(
            &mut buttons,
            "Find in terminal output",
            find,
            Icon::Search,
            console.output.search.is_some(),
        );
        manager.watch("Find terminal output", &hit);
        if hit.clicked() {
            action = Some(Action::Find);
        }
        let hit = tool(
            &mut buttons,
            "Scroll to latest output",
            bottom,
            Icon::ChevronDown,
            false,
        );
        manager.watch("Latest terminal output", &hit);
        if hit.clicked() {
            action = Some(Action::Latest);
        }
        location_bar.max.x = split.left();
    }
    let space = location_bar.shrink2(vec2(6., 0.));
    if space.width() > 12. {
        if let Some(entry) = entry {
            location(ui, space, entry);
        } else {
            let label = if !active {
                "Terminal offline"
            } else if console.ready() {
                "Terminal ready"
            } else {
                "Checking sessions…"
            };
            fit_font(ui.painter(), space, label, FontId::monospace(11.5), MUTED);
        }
    }
    action
}

fn height(rect: Rect) -> f32 {
    if rect.width() < 410. { 56. } else { 30. }
}

pub(super) fn body(rect: Rect) -> Rect {
    Rect::from_min_max(
        rect.min + vec2(38., height(rect) + 3.),
        rect.max - vec2(8., 5.),
    )
}

pub(super) fn panel(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    active: bool,
) -> (Rect, Option<Action>) {
    let rect = ui.max_rect();
    let top = rect.top() + height(rect);
    let left = rect.left() + 30.;
    let header = Rect::from_min_max(pos2(left, rect.top()), pos2(rect.right(), top));
    let enabled = active && !console.writing() && !console.confirming();
    let opening = if active && console.ready() {
        let bounds = Rect::from_min_max(rect.min + vec2(3., 3.), pos2(left, rect.bottom() - 3.));
        let (choice, new) = rail(
            &mut sub(ui, bounds, "terminal rail"),
            manager,
            console,
            enabled,
        );
        if let Some(key) = choice {
            console.select(&key);
        }
        new
    } else {
        false
    };
    let action = controls(
        &mut sub(ui, header, "terminal toolbar"),
        manager,
        console,
        active,
        enabled,
    );
    (
        body(rect),
        if opening { Some(Action::Open) } else { action },
    )
}
