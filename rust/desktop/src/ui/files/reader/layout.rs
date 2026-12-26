use super::*;

const HANDLE: f32 = 8.;
const SIDE_MIN: f32 = 184.;
const BELOW_MIN: f32 = 116.;

#[derive(Default)]
pub(super) struct Split {
    pub large: bool,
    roomy: bool,
    across: Option<f32>,
    down: Option<f32>,
}

impl Split {
    pub(super) fn can_expand(&self) -> bool {
        self.roomy
    }

    // Keep both portions useful. For very short tiles a selected file
    // temporarily takes the whole tile until the user closes the preview.
    pub(super) fn split(&mut self, ui: &mut Ui, selected: bool) -> (Option<Rect>, Rect) {
        let area = ui.available_rect_before_wrap();
        let across = area.width() >= 460.;
        self.roomy = across || area.height() >= 286.;
        if selected && (self.large || !self.roomy) {
            return (None, area);
        }
        self.large = false;
        let (value, span, start, min, preferred) = if across {
            (&mut self.across, area.width(), area.left(), SIDE_MIN, 0.39)
        } else {
            (&mut self.down, area.height(), area.top(), BELOW_MIN, 0.45)
        };
        let room = (span - HANDLE).max(1.);
        let min = min.min(room / 2.);
        let cut = |f: f32| start + (f * room).clamp(min, room - min).round();
        let parts = |pos: f32| {
            if across {
                (
                    area.with_max_x(pos),
                    area.with_min_x(pos).with_max_x(pos + HANDLE),
                    area.with_min_x(pos + HANDLE),
                )
            } else {
                (
                    area.with_max_y(pos),
                    area.with_min_y(pos).with_max_y(pos + HANDLE),
                    area.with_min_y(pos + HANDLE),
                )
            }
        };
        let (_, handle, _) = parts(cut(value.unwrap_or(preferred)));
        let grab = ui
            .interact(
                handle,
                ui.make_persistent_id(("preview split", across)),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(if across {
                CursorIcon::ResizeHorizontal
            } else {
                CursorIcon::ResizeVertical
            })
            .on_hover_text("Drag to resize preview · Double-click to reset");
        if grab.double_clicked() {
            *value = None;
        } else if grab.dragged()
            && let Some(pos) = grab.interact_pointer_pos()
        {
            let cursor = if across { pos.x } else { pos.y };
            *value = Some(((cursor - start - HANDLE / 2.) / room).clamp(0., 1.));
        }
        let (tree, handle, page) = parts(cut(value.unwrap_or(preferred)));
        let divider = if grab.hovered() || grab.dragged() {
            SECONDARY
        } else {
            EDGE
        };
        if across {
            ui.painter()
                .vline(handle.center().x, handle.y_range(), (1., divider));
        } else {
            ui.painter()
                .hline(handle.x_range(), handle.center().y, (1., divider));
        }
        (Some(tree), page)
    }
}
