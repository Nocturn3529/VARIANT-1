use super::*;
use eframe::egui::scroll_area::ScrollBarVisibility;

const TABS: f32 = 30.;
const NAV: f32 = 38.;
const MAX_ADDRESS: usize = 8192;

#[derive(Default)]
pub(super) struct Address {
    text: String,
    committed: String,
    edited: bool,
}

impl Address {
    fn sync(&mut self, url: &str) {
        if url != self.committed {
            self.committed = url.to_owned();
            if !self.edited {
                self.text.clone_from(&self.committed);
            }
        }
    }

    fn revert(&mut self) {
        self.text.clone_from(&self.committed);
        self.edited = false;
    }
}

fn editor(owner: &str, id: u64) -> Id {
    Id::unique(("windows-address", owner, id))
}

fn button(
    ui: &mut Ui,
    rect: Rect,
    label: &str,
    icon: Icon,
    enabled: bool,
    targets: &mut Targets,
) -> bool {
    let mut cell = sub(ui, rect, label);
    if !enabled {
        cell.disable();
        cell.set_opacity(0.42);
    }
    let hit = tool(&mut cell, label, rect, icon, false);
    targets.watch(label, &hit);
    enabled && hit.clicked()
}

fn strip(
    ui: &mut Ui,
    rect: Rect,
    state: &State,
    active: u64,
    reveal: bool,
    targets: &mut Targets,
) -> Option<Command> {
    let mut area = rect;
    area.max.x -= 30.;
    let add = Rect::from_center_size(rect.right_center() - vec2(15., 0.), vec2(26., 26.));
    let mut action =
        button(ui, add, "New browser tab", Icon::Plus, true, targets).then_some(Command::Add);
    let mut tabs = sub(ui, area, "tab strip");
    let width = (area.width() / state.tabs.len().max(1) as f32).clamp(104., 206.);
    ScrollArea::horizontal()
        .id_salt("browser tabs")
        .auto_shrink([false, false])
        .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
        .show(&mut tabs, |ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.horizontal(|ui| {
                let focused = ui.memory(|mem| mem.focused());
                for (i, tab) in state.tabs.iter().enumerate() {
                    let selected = tab.id == active;
                    let title = match (tab.title.trim(), tab.url.as_str()) {
                        ("", "") => "New tab",
                        ("", url) => url,
                        (title, _) => title,
                    };
                    let (_, slot) = ui.allocate_space(vec2(width, TABS));
                    let close = Rect::from_min_max(slot.right_top() - vec2(24., 0.), slot.max);
                    let body = Rect::from_min_max(slot.min, close.left_bottom());
                    let id = ui.make_persistent_id(("tab", tab.id));
                    let hit = ui.interact(body, id, Sense::click());
                    let remove = ui.interact(close, id.with("close"), Sense::click());
                    hit.widget_info(|| {
                        WidgetInfo::selected(Role::Tab, ui.is_enabled(), selected, title)
                    });
                    remove.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, ui.is_enabled(), format!("Close {title}"))
                    });
                    #[cfg(feature = "smoke")]
                    {
                        targets.watch(&format!("Tab {i}"), &hit);
                        targets.watch(&format!("Close tab {i}"), &remove);
                    }
                    if selected && reveal || hit.gained_focus() || remove.gained_focus() {
                        ui.scroll_to_rect(slot, None);
                    }
                    if remove.clicked() || remove.middle_clicked() || hit.middle_clicked() {
                        action = Some(Command::Close(tab.id));
                    } else if hit.clicked() {
                        hit.request_focus();
                        if !selected {
                            action = Some(Command::Select(tab.id));
                        }
                    } else if focused == Some(id) && action.is_none() {
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                id,
                                EventFilter {
                                    horizontal_arrows: true,
                                    ..Default::default()
                                },
                            )
                        });
                        let count = state.tabs.len();
                        let next = ui.input_mut(|input| {
                            if input.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                                Some((i + count - 1) % count)
                            } else if input.consume_key(Modifiers::NONE, Key::ArrowRight) {
                                Some((i + 1) % count)
                            } else {
                                None
                            }
                        });
                        if let Some(index) = next {
                            let next = state.tabs[index].id;
                            let focus = ui.make_persistent_id(("tab", next));
                            ui.memory_mut(|m| m.request_focus(focus));
                            action = Some(Command::Select(next));
                        }
                    }
                    let hot =
                        ui.rect_contains_pointer(slot) || hit.has_focus() || remove.has_focus();
                    let p = ui.painter();
                    if hot || selected {
                        p.rect_filled(
                            slot.shrink2(vec2(2., 3.)),
                            3.,
                            if hot { RAISED } else { PANEL },
                        );
                    }
                    let color = if selected || hot { PAPER } else { SECONDARY };
                    let center = slot.left_center() + vec2(15., 0.);
                    if tab.loading
                        || state
                            .downloads
                            .iter()
                            .any(|d| d.tab == tab.id && downloads::busy(d))
                    {
                        p.circle_filled(center, 3., GREEN);
                    } else {
                        symbol(p, center, Icon::Globe, MUTED);
                    }
                    fit(
                        p,
                        Rect::from_min_max(body.min + vec2(28., 0.), body.max),
                        title,
                        11.5,
                        color,
                    );
                    if hot || selected {
                        symbol(
                            p,
                            close.center(),
                            Icon::Close,
                            if remove.hovered() || remove.has_focus() {
                                PAPER
                            } else {
                                MUTED
                            },
                        );
                    }
                    if selected {
                        p.hline(slot.shrink(7.).x_range(), slot.bottom() - 1., (2., PAPER));
                    }
                    hit.on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(title);
                    remove
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Close tab");
                }
            });
        });
    action
}

impl Controls {
    pub(super) fn keyboard(&mut self, ctx: &Context, owner: &str, tab: u64) -> bool {
        let field = editor(owner, tab);
        let editing = ctx.memory(|m| m.has_focus(field));
        if !editing && ctx.egui_wants_keyboard_input() {
            return false;
        }
        if editing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if let Some(address) = self.addresses.get_mut(&tab) {
                address.revert();
            }
            ctx.memory_mut(|m| m.surrender_focus(field));
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::L)) {
            self.focus = true;
            return true;
        }
        self.pending = ctx.input_mut(|i| {
            if i.consume_key(Modifiers::COMMAND, Key::T) {
                Some(Command::Add)
            } else if i.consume_key(Modifiers::COMMAND, Key::W) {
                Some(Command::Close(tab))
            } else if i.consume_key(Modifiers::COMMAND, Key::R) {
                Some(Command::Reload(tab))
            } else if i.consume_key(Modifiers::ALT, Key::ArrowLeft) {
                Some(Command::Back(tab))
            } else if i.consume_key(Modifiers::ALT, Key::ArrowRight) {
                Some(Command::Forward(tab))
            } else {
                None
            }
        });
        self.pending.is_some()
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        owner: &str,
        state: &State,
        tab: &Tab,
        targets: &mut Targets,
    ) -> (Rect, Option<Command>) {
        self.addresses
            .retain(|id, _| state.tabs.iter().any(|t| t.id == *id));
        let changed = self.active != Some(tab.id);
        self.active = Some(tab.id);
        let focus = std::mem::take(&mut self.focus)
            || changed && tab.url.is_empty() && !self.addresses.contains_key(&tab.id);
        let address = self.addresses.entry(tab.id).or_default();
        address.sync(&tab.url);
        let bounds = ui.max_rect();
        let header = Rect::from_min_size(bounds.min, vec2(bounds.width(), TABS));
        let nav = Rect::from_min_size(header.left_bottom(), vec2(bounds.width(), NAV));
        let mut guest = Rect::from_min_max(nav.left_bottom() + vec2(1., 0.), bounds.max);
        let top = strip(ui, header, state, tab.id, changed, targets);
        let bar = address.bar(ui, nav, editor(owner, tab.id), tab, focus, targets);
        let downloads = downloads::draw(ui, &mut guest, tab.id, &state.downloads, targets);
        if let Some(message) = &state.error {
            let rect = guest
                .split_top_bottom_at_y((guest.top() + 25.).min(guest.bottom()))
                .0;
            let mut alert = sub(ui, rect.shrink2(vec2(7., 2.)), "browser error");
            alert
                .add(
                    Label::new(RichText::new(message).size(12.).color(Color32::LIGHT_RED))
                        .truncate(),
                )
                .on_hover_text(message);
            guest.min.y = rect.bottom();
        }
        let shortcut = self.pending.take().filter(|action| {
            !changed
                && match action {
                    Command::Back(_) => tab.can_back,
                    Command::Forward(_) => tab.can_forward,
                    Command::Reload(_) => tab.can_reload && !tab.loading,
                    _ => true,
                }
        });
        let command = top.or(downloads).or(bar).or(shortcut);
        match command {
            Some(Command::Back(_) | Command::Forward(_) | Command::Reload(_)) => address.revert(),
            Some(Command::Navigate(_, _)) => address.edited = false,
            _ => {}
        }
        (guest, command)
    }
}

impl Address {
    fn bar(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        field: Id,
        tab: &Tab,
        focus: bool,
        targets: &mut Targets,
    ) -> Option<Command> {
        let mut row = sub(ui, rect, ("navigation", tab.id));
        let step = if rect.width() < 350. { 26. } else { 31. };
        let square = |index: f32| {
            Rect::from_center_size(
                rect.left_center() + vec2(5. + (index + 0.5) * step, 0.),
                Vec2::splat(step - 3.),
            )
        };
        let mut command = None;
        for (index, name, icon, enabled, action) in [
            (0., "Back", Icon::Back, tab.can_back, Command::Back(tab.id)),
            (
                1.,
                "Forward",
                Icon::Forward,
                tab.can_forward,
                Command::Forward(tab.id),
            ),
            if tab.loading {
                (2., "Stop loading", Icon::Close, true, Command::Stop(tab.id))
            } else {
                (
                    2.,
                    "Reload",
                    Icon::Refresh,
                    tab.can_reload,
                    Command::Reload(tab.id),
                )
            },
        ] {
            if button(&mut row, square(index), name, icon, enabled, targets) {
                command = Some(action);
            }
        }
        let bounds = Rect::from_min_max(
            pos2(rect.left() + 6. + 3. * step, rect.center().y - 14.),
            pos2(rect.right() - step - 6., rect.center().y + 14.),
        );
        let frame = Frame::NONE
            .inner_margin(Margin::symmetric(7, 0))
            .fill(Color32::from_gray(5))
            .stroke((
                1.,
                if ui.memory(|m| m.has_focus(field)) {
                    MUTED
                } else {
                    EDGE
                },
            ));
        let hit = row.put(
            bounds,
            TextEdit::singleline(&mut self.text)
                .id(field)
                .hint_text("Address")
                .font(FontId::monospace(11.5))
                .frame(frame)
                .align(Align2::LEFT_CENTER)
                .desired_width(bounds.width())
                .char_limit(MAX_ADDRESS),
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Browser address"));
        targets.watch("Address", &hit);
        self.edited |= hit.changed();
        if focus {
            hit.request_focus();
        }
        if (hit.gained_focus() || focus)
            && let Some(mut state) = TextEdit::load_state(ui.ctx(), field)
        {
            state
                .cursor
                .set_char_range(Some(text::CCursorRange::select_all_str(&self.text)));
            state.store(ui.ctx(), field);
        }
        let go = Rect::from_center_size(
            rect.right_center() - vec2(5. + step / 2., 0.),
            Vec2::splat(step - 3.),
        );
        let submit = button(
            &mut row,
            go,
            "Go",
            Icon::Forward,
            !self.text.trim().is_empty(),
            targets,
        ) || hit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if submit && !self.text.trim().is_empty() {
            hit.surrender_focus();
            command = Some(Command::Navigate(tab.id, self.text.trim().to_owned()));
        }
        command
    }
}
