use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Order {
    #[default]
    Git,
    Path,
    Name,
    Status,
    Folder,
}

pub(super) fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

impl Order {
    pub fn sort(self, indices: &mut [usize], rows: &[Change]) {
        if self == Self::Git {
            return;
        }
        indices.sort_unstable_by_key(|&index| {
            let file = &rows[index];
            let name = file.path.as_str();
            let first = match self {
                Self::Git | Self::Path => name,
                Self::Name => name.rsplit('/').next().unwrap_or(name),
                Self::Status => file.status,
                Self::Folder => directory(name),
            };
            (first, name)
        });
    }

    pub fn options(&mut self, ui: &mut Ui) {
        ui.weak("Organize files");
        for (key, text) in [
            (Self::Git, "Git order"),
            (Self::Path, "By path"),
            (Self::Name, "By filename"),
            (Self::Status, "By status"),
            (Self::Folder, "Group by folder"),
        ] {
            if ui.selectable_value(self, key, text).clicked() {
                ui.close();
            }
        }
    }
}

// Resolve the destination in the table being displayed, never by path alone.
// Staged and working changes for the same path are distinct destinations.
pub(super) fn files(ui: &mut Ui, order: &[usize], current: usize) -> Option<usize> {
    if order.len() < 2 {
        return None;
    }
    let position = order.iter().position(|&id| id == current)?;
    let step = stepper(ui, "file", position, order.len())?;
    order.get(step).copied()
}

pub(super) fn stepper(ui: &mut Ui, unit: &str, current: usize, count: usize) -> Option<usize> {
    let mut step = None;
    let prefix = match unit {
        "file" if ui.available_width() >= 254. => "File ",
        "hunk" if ui.available_width() >= 190. => "Hunk ",
        _ => "",
    };
    let label = format!("{prefix}{}/{}", current + 1, count);
    let font = FontId::monospace(11.);
    let width = ui
        .painter()
        .layout_no_wrap(label.clone(), font.clone(), SECONDARY)
        .size()
        .x
        + 8.;
    let rect = ui.allocate_space(vec2(44. + width, 22.)).1;
    for (previous, x) in [(true, rect.left()), (false, rect.right() - 22.)] {
        let name = if previous {
            format!("Previous {unit}")
        } else {
            format!("Next {unit}")
        };
        let area = Rect::from_min_size(pos2(x, rect.top()), Vec2::splat(22.));
        let response = ui.interact(area, ui.scope_id().with(&name), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, response.enabled(), &name));
        let p = ui.painter();
        if response.hovered() || response.has_focus() {
            p.rect_filled(area, 0., RAISED);
        }
        let dx = if previous { -2. } else { 2. };
        let center = area.center();
        p.add(Shape::line(
            vec![
                center + vec2(-dx, -4.),
                center + vec2(dx, 0.),
                center + vec2(-dx, 4.),
            ],
            (1.4, SECONDARY),
        ));
        if response
            .on_hover_text(name)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            step = Some(if previous {
                (current + count - 1) % count
            } else {
                (current + 1) % count
            });
        }
    }
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, SECONDARY);
    ui.interact(
        rect.shrink2(vec2(22., 0.)),
        ui.scope_id().with(unit),
        Sense::hover(),
    )
    .on_hover_text(format!("{} of {count} {unit}s", current + 1));
    step
}

pub(super) fn folder(ui: &mut Ui, group: &str, count: usize, open: bool) -> bool {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::click());
    let label = if group.is_empty() {
        "Project root"
    } else {
        group
    };
    let title = format!("{label}  ·  {count}");
    response.widget_info(|| WidgetInfo::labeled(Role::Button, response.enabled(), &title));
    let painter = ui.painter();
    if response.hovered() || response.has_focus() {
        painter.rect_filled(r, 0., RAISED);
    }
    symbol(
        painter,
        r.left_center() + vec2(11., 0.),
        chevron(open),
        MUTED,
    );
    symbol(
        painter,
        r.left_center() + vec2(30., 0.),
        Icon::Folder,
        MUTED,
    );
    let tag = painter.text(
        r.right_center() - vec2(8., 0.),
        Align2::RIGHT_CENTER,
        count,
        FontId::monospace(11.),
        MUTED,
    );
    fit(
        painter,
        Rect::from_min_max(r.min + vec2(44., 0.), pos2(tag.left() - 4., r.bottom())),
        label,
        12.,
        SECONDARY,
    );
    response
        .on_hover_text(title)
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
}
