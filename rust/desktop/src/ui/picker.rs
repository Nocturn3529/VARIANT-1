mod onboarding;
mod specimen;
use super::*;
use crate::models::{Choice, Filter, ModelKey, Pick, Preferences};
use std::path::Path;

const ROW: f32 = 55.;
const REASONING_HELP: &str =
    "Chat shows the reasoning text or summary the model returns. Some models return neither.";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Walkthrough {
    #[default]
    Start,
    Later,
    Local,
    Cloud,
    Done,
}

impl Walkthrough {
    const FILE: &'static str = "model-setup-v1";
    fn load(profile: &Path) -> Self {
        let path = profile.join(Self::FILE);
        if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= 8) {
            return Self::Start;
        }
        match std::fs::read(path).as_deref() {
            Ok(b"local") => Self::Local,
            Ok(b"cloud") => Self::Cloud,
            Ok(b"later") => Self::Later,
            Ok(b"done") => Self::Done,
            _ => Self::Start,
        }
    }

    pub(super) fn store(&mut self, profile: &Path, next: Self) -> std::io::Result<()> {
        use std::io::Write;
        *self = next;
        let data = match next {
            Self::Start => "start",
            Self::Later => "later",
            Self::Local => "local",
            Self::Cloud => "cloud",
            Self::Done => "done",
        };
        let mut file = tempfile::NamedTempFile::new_in(profile)?;
        file.write_all(data.as_bytes())?;
        file.persist(profile.join(Self::FILE))?;
        Ok(())
    }
}

fn model_variant<'a>(provider: Option<&str>, label: &'a str) -> Option<(&'a str, &'a str)> {
    match provider? {
        "hermes" => [":free", ":paid"].into_iter().find_map(|tag| {
            let (name, rest) = label.split_once(tag)?;
            (rest.is_empty() || rest.starts_with(" · ")).then_some((name, tag))
        }),
        "lmstudio" => {
            let index = label.find(['@', ':'])?;
            let (name, variant) = label.split_at(index);
            let tag = variant.split(" · ").next()?;
            Some((name, tag))
        }
        _ => None,
    }
}

pub(super) fn fit_model(
    p: &Painter,
    rect: Rect,
    label: &str,
    provider: Option<&str>,
    size: f32,
    tint: Color32,
) {
    if let Some((name, tag)) = model_variant(provider, label) {
        let width = |text: &str| {
            p.layout_no_wrap(text.to_owned(), FontId::proportional(size), tint)
                .size()
                .x
        };
        if width(label) > rect.width() {
            let tag = if width(tag) + size + 2. > rect.width()
                && let Some(index) = tag.rfind(':')
            {
                &tag[index..]
            } else {
                tag
            };
            let mut leading = rect;
            leading.max.x -= width(tag) + 2.;
            if leading.width() > size {
                fit(p, leading, name, size, tint);
            }
            let mut suffix = rect;
            suffix.min.x = leading
                .right()
                .min(rect.left() + width(name))
                .max(rect.left());
            fit(p, suffix, tag, size, tint);
            return;
        }
    }
    fit(p, rect, label, size, tint);
}

enum RowAction {
    Select,
    Favorite,
    None,
}

fn needs_go_list(deck: &Deck) -> bool {
    deck.go_listing_needed
        || (deck
            .current()
            .is_some_and(|chat| chat.route["provider"] == "opencode-go")
            && !deck.models_loading()
            && !deck
                .catalog
                .iter()
                .any(|c| c.key.provider == "opencode-go" && c.disabled_reason.is_none()))
}

#[derive(Default)]
enum Page {
    #[default]
    Models,
    Providers,
    Inspect(specimen::Inspector),
    Reasoning(ModelKey, Option<u64>),
}

#[derive(Default)]
pub(crate) struct Picker {
    pub query: String,
    pub prefs: Preferences,
    pub(super) walkthrough: Walkthrough,
    onboarding: Option<onboarding::Step>,
    owner: Option<(u64, String)>,
    group: Filter,
    focus: bool,
    highlight: Option<ModelKey>,
    page: Page,
    future: bool,
    offset: f32,
    results: Option<(u64, Vec<usize>)>,
    reset: bool,
    write_failed: bool,
    #[cfg(feature = "smoke")]
    pub rows: Vec<(usize, Rect)>,
    #[cfg(feature = "smoke")]
    pub targets: std::collections::HashMap<String, Pos2>,
}

impl Picker {
    fn list_status(&mut self, ui: &mut Ui, deck: &mut Deck) -> Option<Value> {
        #[cfg(feature = "smoke")]
        {
            self.rows.clear();
            self.targets.clear();
        }
        if deck.models_loading() {
            ui.weak("Loading model list…");
            return None;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Model list unavailable.");
            ui.add_enabled(deck.ready(), Button::new("Reload models"))
                .clicked()
                .then(|| deck.refresh_models())
        })
        .inner
    }

    pub(super) fn load(profile: &Path) -> Self {
        Self {
            prefs: Preferences::load(profile),
            walkthrough: Walkthrough::load(profile),
            ..Self::default()
        }
    }

    pub(super) fn remember(&mut self, profile: &Path, key: ModelKey) {
        self.prefs.remember(key);
        self.results = None;
        self.write_failed = self.prefs.save(profile).is_err();
    }

    fn refresh(&mut self, deck: &mut Deck) -> Value {
        // Retain the revision guard so a keypress queued for the old catalog
        // cannot select its replacement while the response arrives.
        self.focus = true;
        self.highlight = None;
        deck.refresh_models()
    }

    pub(super) fn open_defaults(&mut self) {
        self.open();
        self.future = true;
    }

    pub(super) fn open(&mut self) {
        self.onboarding = None;
        self.owner = None;
        self.future = false;
        self.query.clear();
        self.filter(Filter::All);
    }

    fn filter(&mut self, group: Filter) {
        self.group = group;
        self.focus = true;
        self.reset = true;
        self.page = Page::Models;
        self.highlight = None;
    }

    pub(super) fn back(&mut self) -> bool {
        if self.onboarding.take().is_some() {
            return false;
        }
        if let Page::Inspect(view) = &mut self.page
            && view.cancel_search()
        {
            return true;
        }
        if !matches!(self.page, Page::Models) {
            self.page = Page::Models;
            self.focus = true;
        } else if self.future {
            self.open();
        } else {
            return false;
        }
        true
    }

    fn controls(&mut self, ui: &mut Ui, catalog: &[Choice], active: &str, wide: bool) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 37.), Sense::hover());
        let entry = ui.put(
            Rect::from_min_max(bar.min + vec2(31., 7.), bar.max - vec2(86., 6.)),
            TextEdit::singleline(&mut self.query)
                .id(Id::unique(("model-search", active)))
                .char_limit(256)
                .frame(Frame::NONE)
                .font(FontId::proportional(14.))
                .hint_text(if self.future {
                    "Choose a model for new chats"
                } else {
                    "Search models or providers"
                }),
        );
        let clear = Rect::from_center_size(bar.right_center() - vec2(71., 0.), Vec2::splat(26.));
        let cleared =
            !self.query.is_empty() && tool(ui, "Clear search", clear, Icon::Close, false).clicked();
        if cleared {
            self.query.clear();
        }
        if self.focus || cleared {
            entry.request_focus();
            self.focus = false;
        }
        if entry.changed() || cleared {
            self.highlight = None;
            self.reset = true;
        }
        let painter = ui.painter();
        symbol(
            painter,
            bar.left_center() + vec2(14., 0.),
            Icon::Search,
            if entry.has_focus() { PAPER } else { MUTED },
        );
        painter.hline(bar.x_range(), bar.bottom(), (1., EDGE));
        if wide {
            return;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            ui.spacing_mut().button_padding = vec2(6., 4.);
            for (filter, title) in [
                (Filter::All, "All"),
                (Filter::Favorites, "Favorites"),
                (Filter::Recent, "Recent"),
            ] {
                let selected = self.group == filter;
                let tab = ui.selectable_label(
                    selected,
                    RichText::new(title)
                        .size(12.)
                        .color(if selected { PAPER } else { MUTED }),
                );
                #[cfg(feature = "smoke")]
                self.targets.insert(title.into(), tab.rect.center());
                if tab.clicked() {
                    self.filter(filter);
                }
            }
            let provider = if let Filter::Provider(id) = &self.group {
                catalog
                    .iter()
                    .find(|c| c.key.provider == *id)
                    .map(|c| c.provider_name.as_str())
            } else {
                None
            };
            self.provider_button(ui, provider.unwrap_or("Provider"));
        });
    }

    fn provider_button(&mut self, ui: &mut Ui, label: &str) {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 25.), Sense::click());
        let p = ui.painter();
        if response.hovered() || response.has_focus() {
            p.rect_filled(rect, 0., RAISED);
        }
        fit(
            p,
            Rect::from_min_max(rect.min + vec2(7., 0.), rect.max - vec2(20., 0.)),
            label,
            12.,
            SECONDARY,
        );
        symbol(
            p,
            rect.right_center() - vec2(11., 0.),
            Icon::ChevronDown,
            MUTED,
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Filter by provider"));
        #[cfg(feature = "smoke")]
        self.targets
            .insert("Provider".into(), response.rect.center());
        if response
            .on_hover_text("Filter by provider")
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            self.page = Page::Providers;
        }
    }

    fn filter_row(&mut self, ui: &mut Ui, group: Filter, label: &str, count: usize) {
        let selected = self.group == group;
        let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::click());
        let p = ui.painter();
        if selected || response.hovered() || response.has_focus() {
            p.rect_filled(r, 0., if selected { RAISED } else { PANEL });
            if selected {
                p.vline(
                    r.left() + 1.,
                    r.center().y - 7. ..=r.center().y + 7.,
                    (2., GREEN),
                );
            }
        }
        let tint = if selected { GREEN } else { MUTED };
        let icon = r.left_center() + vec2(15., 0.);
        let mut left = 30.;
        match &group {
            Filter::All => symbol(p, icon, Icon::Model, tint),
            Filter::Recent => symbol(p, icon, Icon::Clock, tint),
            Filter::Favorites => star_icon(p, icon, selected, response.hovered()),
            Filter::Provider(_) => left = 8.,
        }
        let n = p.text(
            r.right_center() - vec2(8., 0.),
            Align2::RIGHT_CENTER,
            count.to_string(),
            FontId::monospace(11.),
            MUTED,
        );
        fit(
            p,
            Rect::from_min_max(r.min + vec2(left, 0.), pos2(n.left() - 6., r.bottom())),
            label,
            12.,
            if selected { PAPER } else { SECONDARY },
        );
        response
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{label} ({count})")));
        #[cfg(feature = "smoke")]
        {
            let target = match &group {
                Filter::Provider(id) => id.as_str(),
                Filter::All => "All",
                _ => label,
            };
            self.targets.insert(target.into(), r.center());
        }
        if response
            .on_hover_text(label)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            self.filter(group);
        }
    }

    fn providers(&mut self, ui: &mut Ui, deck: &Deck, height: f32, rail: bool) {
        let mut providers = std::collections::HashMap::new();
        let (mut saved, mut recent) = (0, 0);
        for choice in &deck.catalog {
            let item = providers
                .entry(choice.key.provider.as_str())
                .or_insert((choice.provider_name.as_str(), 0usize));
            item.1 += 1;
            saved += usize::from(self.prefs.favorites.contains(&choice.key));
            recent += usize::from(self.prefs.recent.contains(&choice.key));
        }
        let mut providers = providers.into_iter().collect::<Vec<_>>();
        providers.sort_by_key(|(id, (name, _))| (name.to_lowercase(), *id));
        ScrollArea::vertical()
            .id_salt(("providers", rail))
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.;
                if rail {
                    self.filter_row(ui, Filter::All, "All models", deck.catalog.len());
                    self.filter_row(ui, Filter::Favorites, "Favorites", saved);
                    self.filter_row(ui, Filter::Recent, "Recent", recent);
                    ui.add_space(5.);
                    ui.separator();
                    self.provider_button(ui, "Providers");
                }
                for (id, (label, count)) in providers {
                    self.filter_row(ui, Filter::Provider(id.into()), label, count);
                }
            });
    }

    fn reasoning(
        &self,
        ui: &mut Ui,
        deck: &Deck,
        key: &ModelKey,
        height: f32,
    ) -> Option<(usize, Pick)> {
        let Some((idx, c)) = deck
            .catalog
            .iter()
            .enumerate()
            .find(|(_, c)| c.key == *key && c.disabled_reason.is_none())
        else {
            ui.weak("This model is no longer available.");
            return None;
        };
        let current = deck
            .current()
            .map(|chat| &chat.route)
            .filter(|r| key.matches(r));
        let mut choose = None;
        ScrollArea::vertical()
            .id_salt(("reasoning", key))
            .max_height(height)
            .show(ui, |ui| {
                let title = Label::new(RichText::new(&c.label).strong());
                ui.add(if matches!(key.provider.as_str(), "hermes" | "lmstudio") {
                    title.wrap()
                } else {
                    title.truncate()
                })
                .on_hover_text(&key.model);
                ui.weak(&c.provider_name);
                ui.separator();
                if c.toggle {
                    ui.weak("Reasoning");
                    let value = current
                        .and_then(|r| r["reasoning_enabled"].as_bool())
                        .or(c.default_enabled);
                    for (enabled, name) in [(true, "On"), (false, "Off")] {
                        if ui
                            .add_sized(
                                [ui.available_width(), 28.],
                                Button::selectable(value == Some(enabled), name),
                            )
                            .clicked()
                        {
                            choose = Some((idx, Pick::Toggle(enabled)));
                        }
                    }
                } else {
                    ui.weak("Reasoning effort");
                    let value = current
                        .and_then(|r| r["reasoning_effort"].as_str())
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&c.default_effort);
                    for level in &c.efforts {
                        let mut caption = level_name(level);
                        if level == &c.default_effort {
                            caption.push_str("   ·   Default");
                        }
                        if ui
                            .add_sized(
                                [ui.available_width(), 28.],
                                Button::selectable(level == value, caption),
                            )
                            .clicked()
                        {
                            choose = Some((idx, Pick::Effort(level.clone())));
                        }
                    }
                }
                ui.add_space(6.);
                ui.add(Label::new(RichText::new(REASONING_HELP).weak().small()).wrap());
            });
        choose
    }

    fn models(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        height: f32,
        profile: &Path,
    ) -> Option<(usize, Pick)> {
        let searching =
            self.focus || ui.memory(|m| m.has_focus(Id::unique(("model-search", &deck.active))));
        let (up, down, enter) = ui.input_mut(|i| {
            if !searching {
                return (false, false, false);
            }
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if up || down {
            ui.memory_mut(|m| m.move_focus(FocusDirection::None));
            self.focus = true;
        }
        let wide = ui.available_width() >= 460. && height >= 4. * ROW;
        self.controls(ui, &deck.catalog, &deck.active, wide);
        let mut results;
        let ui = if wide {
            let (body, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            let rail = Rect::from_min_size(
                body.min,
                vec2((body.width() * 0.29).clamp(140., 164.), height),
            );
            ui.painter().rect_filled(rail, 0., INK);
            ui.painter().vline(rail.right(), rail.y_range(), (1., EDGE));
            let mut sidebar = sub(ui, rail.shrink(6.), "model-rail");
            self.providers(&mut sidebar, deck, height - 12., true);
            results = sub(
                ui,
                Rect::from_min_max(pos2(rail.right() + 6., body.top()), body.max),
                "model-results",
            );
            &mut results
        } else {
            ui
        };

        let current = if self.future {
            &deck.default_model
        } else {
            deck.current().map_or(&Value::Null, |c| &c.route)
        };
        let changed = self
            .results
            .as_ref()
            .is_some_and(|(revision, _)| *revision != deck.catalog_revision);
        if changed {
            self.highlight = None;
        }
        let result = match self.results.take() {
            Some((revision, rows)) if revision == deck.catalog_revision && !self.reset => rows,
            _ => self
                .prefs
                .results(&deck.catalog, &self.query, &self.group, current),
        };
        let mut choose = None;
        let mut list = ScrollArea::vertical()
            .id_salt("model-choices")
            .max_height(height)
            .auto_shrink([false, false]);
        if self.reset {
            list = list.vertical_scroll_offset(0.);
        }
        if up || down || enter || self.reset && !self.query.is_empty() {
            let enabled = result
                .iter()
                .enumerate()
                .filter(|(_, idx)| {
                    deck.catalog[**idx]
                        .unavailable(self.future, &deck.local_model)
                        .is_none()
                })
                .collect::<Vec<_>>();
            let position = enabled
                .iter()
                .position(|(_, idx)| self.highlight.as_ref() == Some(&deck.catalog[**idx].key));
            let next = match position {
                Some(pos) if up => pos.saturating_sub(1),
                Some(pos) if down => (pos + 1).min(enabled.len() - 1),
                _ => position.unwrap_or(0),
            };
            self.highlight = None;
            if let Some(&(row, &idx)) = enabled.get(next) {
                self.highlight = Some(deck.catalog[idx].key.clone());
                let y = row as f32 * ROW;
                let offset = if self.reset { 0. } else { self.offset };
                list = list.vertical_scroll_offset(offset.clamp((y + ROW - height).max(0.), y));
                if enter && !changed {
                    choose = Some((idx, self.pick()));
                }
            }
        }
        self.reset = false;
        if result.is_empty() {
            self.results = Some((deck.catalog_revision, result));
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), height),
                Layout::top_down(Align::Center),
                |ui| {
                    ui.set_height(height);
                    ui.add_space((height * 0.5 - 28.).max(0.));
                    let (at, _) = ui.allocate_exact_size(Vec2::splat(22.), Sense::hover());
                    symbol_at(ui.painter(), at.center(), Icon::Model, MUTED, 20.);
                    ui.weak(if deck.catalog.is_empty() {
                        "No configured models"
                    } else if !self.query.is_empty() {
                        "No matching models"
                    } else if self.group == Filter::Favorites {
                        "Select a star to save a model here."
                    } else if self.group == Filter::Recent {
                        "Models you use will appear here."
                    } else {
                        "No matching models"
                    });
                },
            );
            return None;
        }
        let mut star = None;
        let output = ui
            .scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                list.show_rows(ui, ROW, result.len(), |ui, range| {
                    for pos in range {
                        let idx = result[pos];
                        match self.row(ui, deck, idx, pos, current) {
                            RowAction::Select => choose = Some((idx, self.pick())),
                            RowAction::Favorite => star = Some(deck.catalog[idx].key.clone()),
                            RowAction::None => {}
                        }
                    }
                })
            })
            .inner;
        self.offset = output.state.clamped_offset().y;
        if let Some(key) = star {
            self.prefs.toggle(&key);
            self.write_failed = self.prefs.save(profile).is_err();
            self.highlight = None;
        } else {
            self.results = Some((deck.catalog_revision, result));
        }
        choose
    }

    fn check(p: &Painter, center: Pos2) {
        p.add(Shape::line(
            vec![
                center + vec2(-5., 0.),
                center + vec2(-1., 4.),
                center + vec2(6., -4.),
            ],
            (1.7, GREEN),
        ));
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        idx: usize,
        pos: usize,
        current: &Value,
    ) -> RowAction {
        let c = &deck.catalog[idx];
        let selected = c.key.matches(current);
        let unavailable = c.unavailable(self.future, &deck.local_model);
        let controls = !self.future && (c.toggle || !c.efforts.is_empty());
        let (region, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let favorite =
            Rect::from_center_size(region.right_center() - vec2(17., 0.), vec2(28., 28.));
        let inspect = favorite.translate(vec2(-28., 0.));
        let end = inspect.left() - 3.;
        let settings = Rect::from_min_max(
            pos2(end - 98., region.center().y - 13.),
            pos2(end, region.center().y + 13.),
        );
        let right = if controls || c.managed.is_some() && !self.future {
            settings.left() - 4.
        } else {
            end
        };
        let rect = Rect::from_min_max(region.min, pos2(right, region.bottom()));
        let id = Id::unique((
            "model-choice",
            &deck.active,
            &c.key,
            c.account_binding.is_some().then_some(deck.catalog_revision),
        ));
        let item = ui.interact(
            rect,
            id,
            if unavailable.is_none() {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let mark = ui.interact(favorite, id.with("favorite"), Sense::click());
        let active = self.highlight.as_ref() == Some(&c.key);
        let info = ui.interact(
            inspect,
            id.with(("info", deck.catalog_revision)),
            Sense::click(),
        );
        let p = ui.painter();
        let over = ui.rect_contains_pointer(region);
        if over || selected || active || item.has_focus() {
            p.rect_filled(
                region,
                0.,
                if selected {
                    RAISED
                } else {
                    Color32::from_gray(29)
                },
            );
        }
        p.hline(region.x_range(), region.bottom() - 0.5, (1., SOFT_LINE));
        if active || item.has_focus() || selected {
            p.vline(
                region.left() + 1.,
                region.center().y - 10. ..=region.center().y + 10.,
                (2., GREEN),
            );
        }
        let mut name = rect.shrink2(vec2(9., 0.)).translate(vec2(0., -9.5));
        if rect.width() > 232. {
            let tag = p.text(
                name.left_center() + vec2(0., 1.),
                Align2::LEFT_CENTER,
                format!("{:02}", pos + 1),
                FontId::monospace(11.),
                if selected || active { GREEN } else { MUTED },
            );
            name.min.x = tag.right() + 10.;
        }
        if selected {
            Self::check(p, rect.right_center() - vec2(10., 0.));
            name.max.x -= 13.;
        }
        fit_model(
            p,
            name,
            &c.label,
            Some(&c.key.provider),
            14.,
            if unavailable.is_none() { PAPER } else { MUTED },
        );
        let description = unavailable
            .map(str::to_owned)
            .unwrap_or_else(|| specimen::summary(c));
        fit_font(
            p,
            name.translate(vec2(0., 20.)),
            &description,
            FontId::monospace(11.),
            Color32::from_gray(162),
        );
        let focused = info.hovered() || info.has_focus();
        if focused {
            p.rect_filled(inspect, 0., EDGE);
        }
        symbol_at(
            p,
            inspect.center(),
            Icon::Info,
            if focused { PAPER } else { MUTED },
            15.,
        );
        info.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                true,
                format!("Inspect and compare {}", c.label),
            )
        });
        if info
            .on_hover_text("Model details and comparison")
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            self.page = Page::Inspect(specimen::Inspector::new(deck, idx, current));
        }
        let saved = self.prefs.favorites.contains(&c.key);
        star_icon(
            p,
            favorite.center(),
            saved,
            mark.hovered() || mark.has_focus(),
        );
        #[cfg(feature = "smoke")]
        if ui.clip_rect().contains(rect.center()) {
            self.rows.push((idx, rect));
            self.targets
                .insert(format!("star-{}", c.key.model), favorite.center());
        }
        let tooltip = if saved {
            "Remove from favorites"
        } else {
            "Add to favorites"
        };
        mark.widget_info(|| WidgetInfo::labeled(Role::Button, true, tooltip));
        if mark
            .on_hover_text(tooltip)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            return RowAction::Favorite;
        }
        item.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                unavailable.is_none(),
                format!("{} · {}", c.label, c.provider_name),
            )
        });
        let hint = if c.detail.is_empty() {
            c.key.model.clone()
        } else {
            format!("{}\n{}", c.key.model, c.detail)
        };
        let item = item.on_hover_text(unavailable.unwrap_or(&hint));
        if unavailable.is_none() && item.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            return RowAction::Select;
        }
        if controls {
            let level = if c.toggle {
                match selected
                    .then(|| current["reasoning_enabled"].as_bool())
                    .flatten()
                    .or(c.default_enabled)
                {
                    Some(true) => "On".into(),
                    Some(false) => "Off".into(),
                    None => "Reasoning".into(),
                }
            } else if selected {
                level_name(
                    current["reasoning_effort"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&c.default_effort),
                )
            } else {
                "Effort".to_owned()
            };
            let response = ui.interact(
                settings,
                id.with("options"),
                if unavailable.is_none() {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            if response.hovered() || response.has_focus() {
                p.rect_filled(settings, 0., Color32::from_gray(44));
            }
            p.rect_stroke(
                settings,
                0.,
                (
                    1.,
                    if response.has_focus() {
                        GREEN
                    } else {
                        Color32::from_gray(52)
                    },
                ),
                StrokeKind::Inside,
            );
            let wide_label = level.len() > 7;
            if !wide_label {
                symbol_at(
                    p,
                    settings.left_center() + vec2(13., 0.),
                    Icon::Bulb,
                    SECONDARY,
                    14.,
                );
            }
            fit(
                p,
                Rect::from_min_max(
                    settings.min + vec2(if wide_label { 7. } else { 25. }, 0.),
                    settings.max - vec2(19., 0.),
                ),
                &level,
                11.5,
                if unavailable.is_none() {
                    SECONDARY
                } else {
                    MUTED
                },
            );
            symbol(
                p,
                settings.right_center() - vec2(10., 0.),
                Icon::ChevronDown,
                MUTED,
            );
            response.widget_info(|| {
                WidgetInfo::labeled(Role::Button, unavailable.is_none(), "Reasoning options")
            });
            if unavailable.is_none()
                && response
                    .on_hover_text(format!("Reasoning options\n{REASONING_HELP}"))
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
            {
                self.page = Page::Reasoning(
                    c.key.clone(),
                    c.account_binding.is_some().then_some(deck.catalog_revision),
                );
            }
        } else if !self.future
            && let Some(label) = c.managed
        {
            symbol_at(
                p,
                settings.left_center() + vec2(13., 0.),
                Icon::Bulb,
                MUTED,
                14.,
            );
            fit(
                p,
                Rect::from_min_max(settings.min + vec2(24., 0.), settings.max),
                label,
                11.,
                MUTED,
            );
            ui.interact(settings, id.with("about"), Sense::hover())
                .on_hover_text(format!("This model controls reasoning.\n{REASONING_HELP}"));
        }
        RowAction::None
    }

    fn pick(&self) -> Pick {
        if self.future {
            Pick::Default
        } else {
            Pick::Session
        }
    }

    fn default_bar(&mut self, ui: &mut Ui, deck: &Deck) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::hover());
        let button = Rect::from_center_size(bar.right_center() - vec2(36., 0.), vec2(72., 26.));
        let action = ui.put(
            button,
            Button::new(RichText::new(if self.future { "Cancel" } else { "Change" }).size(12.))
                .corner_radius(0)
                .fill(PANEL),
        );
        #[cfg(feature = "smoke")]
        self.targets.insert("Default".into(), button.center());
        if action.clicked() {
            if self.future {
                self.open();
            } else {
                self.open_defaults();
            }
        }
        let p = ui.painter();
        let label = if self.future {
            "Choose for new chats only".to_owned()
        } else if self.write_failed {
            "Could not save favorites or recent models.".into()
        } else {
            let value = deck.default_model["model"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("Not set");
            let name = deck
                .catalog
                .iter()
                .find(|c| c.key.matches(&deck.default_model))
                .map_or_else(
                    || value.to_owned(),
                    |c| format!("{} · {}", c.label, c.provider_name),
                );
            if deck.automatic_default {
                format!("{name} · Auto")
            } else {
                name
            }
        };
        let mut inset = 7.;
        if bar.width() >= 250. {
            let center = bar.left_center() + vec2(12., 0.);
            if self.future {
                Self::check(p, center);
            } else {
                symbol(p, center, Icon::Plus, MUTED);
            }
            inset = 26.;
        }
        if !self.future && !self.write_failed {
            let heading = p.text(
                bar.left_center() + vec2(inset, 0.),
                Align2::LEFT_CENTER,
                "New chats",
                FontId::proportional(12.),
                PAPER,
            );
            inset += heading.width() + 8.;
        }
        let text = Rect::from_min_max(
            bar.min + vec2(inset, 0.),
            pos2(button.left() - 5., bar.bottom()),
        );
        ui.interact(
            text,
            Id::unique(("model-default", &deck.active)),
            Sense::hover(),
        )
        .on_hover_text(&label);
        fit_model(
            p,
            text,
            &label,
            deck.default_model["provider"].as_str(),
            12.,
            if self.future { GREEN } else { MUTED },
        );
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        height: f32,
        profile: &Path,
        usage: Option<&Value>,
    ) -> Option<(usize, Pick)> {
        #[cfg(feature = "smoke")]
        {
            self.rows.clear();
            self.targets.clear();
        }
        if matches!(self.page, Page::Models) {
            let mut height = height;
            if !self.future
                && deck.current().is_some_and(|chat| {
                    chat.route["provider"] == "chatgpt"
                        && deck.catalog.iter().any(|choice| {
                            choice.account_binding.is_some() && choice.key.matches(&chat.route)
                        })
                })
            {
                let before = ui.cursor().top();
                super::accounts::chatgpt_usage(ui);
                ui.separator();
                height -= ui.cursor().top() - before;
            }
            let wide = ui.available_width() >= 460. && height >= 4. * ROW + 115.;
            let overhead = if wide { 115. } else { 139. };
            let capacity = deck.catalog.len().max(if wide { 4 } else { 2 });
            let visible = ((height - overhead) / ROW)
                .floor()
                .clamp(1., capacity as f32);
            let chosen = self.models(ui, deck, visible * ROW, profile);
            ui.separator();
            self.default_bar(ui, deck);
            return chosen;
        }
        if let Page::Inspect(view) = &mut self.page {
            if view.show(ui, deck, height, &self.prefs, usage) {
                self.back();
            }
            return None;
        }
        ui.horizontal(|ui| {
            if ui.button("Back").clicked() {
                self.back();
            }
            ui.strong(if matches!(self.page, Page::Providers) {
                "Providers"
            } else {
                "Reasoning"
            });
        });
        ui.separator();
        match &self.page {
            Page::Models | Page::Inspect(_) => {}
            Page::Providers => self.providers(ui, deck, height - 75., false),
            Page::Reasoning(_, Some(revision)) if *revision != deck.catalog_revision => {
                ui.weak("The account list changed. Go back and select the model again.");
            }
            Page::Reasoning(key, _) => return self.reasoning(ui, deck, key, height - 75.),
        }
        None
    }
}

fn level_name(level: &str) -> String {
    match level {
        "" => "Effort".into(),
        "xhigh" => "XHigh".into(),
        _ => {
            let mut chars = level.chars();
            let first = chars.next().unwrap();
            format!("{}{}", first.to_uppercase(), chars.as_str())
        }
    }
}

fn star_icon(p: &Painter, center: Pos2, on: bool, hover: bool) {
    let tint = if on {
        GREEN
    } else if hover {
        PAPER
    } else {
        MUTED
    };
    let vertices: Vec<_> = (0..10)
        .map(|n| {
            center
                + Vec2::angled((n as f32 * 0.2 - 0.5) * std::f32::consts::PI)
                    * if n % 2 == 0 { 7.5 } else { 3.65 }
        })
        .collect();
    if on {
        for idx in 0..10 {
            p.add(Shape::convex_polygon(
                vec![center, vertices[idx], vertices[(idx + 1) % 10]],
                tint,
                Stroke::NONE,
            ));
        }
    }
    p.add(Shape::closed_line(vertices, (1.25, tint)));
}

impl Desktop {
    fn open_go_listing(&mut self, ctx: &Context) {
        if self.pinned
            || self.trial_profile
            || self.windows.contains(&self.deck.active)
            || !self.deck.ready()
            || self.settings.open
        {
            return;
        }
        // The picker never has a key or authority to contact OpenCode.
        // Accounts reads the current offer before showing its confirmation.
        let command = self.settings_page(settings::Page::Accounts);
        if self.settings.open && self.settings.accounts {
            self.settings.go_models = true;
        }
        self.post(command);
        ctx.request_repaint();
    }

    fn go_listing_button(&mut self, ui: &mut Ui) -> bool {
        let button = ui.add_enabled(
            self.deck.ready(),
            Button::new((
                RichText::new("List OpenCode Go models…").size(12.5),
                Atom::grow(),
                RichText::new("›").size(17.),
            ))
            .min_size(vec2(ui.available_width(), 29.))
            .fill(RAISED),
        );
        self.manager.watch("List OpenCode Go models…", &button);
        if button
            .on_hover_text(
                "Review in Accounts. After restarting, you may need to list Go models again.",
            )
            .clicked()
        {
            self.open_go_listing(ui.ctx());
            return true;
        }
        false
    }

    pub(super) fn picker(&mut self, ui: &mut Ui) {
        if self.pinned
            || self.windows.contains(&self.deck.active)
            || self.models.owner.as_ref().is_some_and(|(epoch, owner)| {
                *epoch != self.deck.epoch || *owner != self.deck.active
            })
        {
            self.menu = false;
            return;
        }
        let opening = self.models.owner.is_none();
        self.models
            .owner
            .get_or_insert_with(|| (self.deck.epoch, self.deck.active.clone()));
        if let Some(step) = self.models.onboarding {
            let screen = ui.ctx().content_rect();
            let id = Id::unique(("first model", &self.deck.active, step));
            let modal = Modal::new(id)
                .area(Modal::default_area(id).fade_in(false))
                .frame(
                    Frame::new()
                        .fill(PANEL)
                        .corner_radius(13)
                        .stroke((1., Color32::from_gray(55)))
                        .shadow(eframe::egui::epaint::Shadow {
                            offset: [0, 12],
                            blur: 34,
                            spread: 1,
                            color: Color32::from_black_alpha(145),
                        }),
                )
                .backdrop_color(Color32::from_black_alpha(142))
                .show(ui.ctx(), |ui| {
                    ui.set_width((screen.width() - 36.).clamp(230., 474.));
                    forms::style(ui);
                    self.onboarding_panel(ui, step, (screen.height() - 46.).max(160.));
                });
            if !opening && modal.should_close() {
                self.menu = false;
            }
            return;
        }
        let (at, w, height) =
            onboarding::placement(ui.ctx().content_rect(), self.composer, self.model);
        let mut choose = None;
        let area = Area::new(Id::unique(("model picker", &self.deck.active)))
            .fade_in(false)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(at)
            .movable(false)
            .order(Order::Foreground)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(0)
                    .shadow(eframe::egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 22,
                        spread: 1,
                        color: Color32::from_black_alpha(85),
                    })
                    .stroke((1., Color32::from_gray(56)))
                    .inner_margin(7)
                    .show(ui, |ui| {
                        ui.set_width(w - 16.);
                        forms::style(ui);
                        ui.spacing_mut().item_spacing = vec2(6., 4.);
                        ui.spacing_mut().interact_size.y = 24.;
                        if !self.deck.catalog_loaded {
                            let request = self.models.list_status(ui, &mut self.deck);
                            self.post(request);
                            if !self.trial_profile && needs_go_list(&self.deck) {
                                self.go_listing_button(ui);
                            }
                            return;
                        }
                        choose = self.model_choices(ui, height);
                    });
            });
        if let Some((idx, pick)) = choose {
            let cmd = self.deck.select(idx, pick);
            self.post(cmd);
            self.menu = false;
        } else if !opening
            && area.response.clicked_elsewhere()
            && !self
                .model
                .contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or_default())
        {
            self.menu = false;
        }
    }
    fn model_choices(&mut self, ui: &mut Ui, height: f32) -> Option<(usize, Pick)> {
        let list = matches!(self.models.page, Page::Models);
        let setup = list
            && !self
                .deck
                .catalog
                .iter()
                .any(|choice| choice.disabled_reason.is_none());
        let recap = !self.models.future
            && !matches!(self.models.page, Page::Providers | Page::Inspect(_))
            && self
                .deck
                .current()
                .is_some_and(|chat| !chat.lines.is_empty());
        if list {
            let right = ui.next_widget_position() + vec2(ui.available_width() - 13., 18.);
            let hit = |ui: &mut Ui, pt: Pos2, name: &str, icon: Icon, enabled: bool| {
                let rect = Rect::from_center_size(pt, Vec2::splat(26.));
                let mut slot = sub(ui, rect, name);
                if !enabled {
                    slot.disable();
                }
                tool(&mut slot, name, rect, icon, false).clicked()
            };
            if hit(
                ui,
                right,
                "Refresh models",
                Icon::Refresh,
                self.deck.ready() && !self.deck.models_loading(),
            ) {
                let request = self.models.refresh(&mut self.deck);
                self.post(Some(request));
                return None;
            }
            if hit(
                ui,
                right - vec2(29., 0.),
                "Local models and engine",
                Icon::Display,
                self.can_open_local_setup(),
            ) {
                self.open_local_setup(ui.ctx());
                return None;
            }
        }
        let offer_go = list
            && !self.trial_profile
            && (needs_go_list(&self.deck)
                || matches!(
                    self.models.query.trim().to_ascii_lowercase().as_str(),
                    "opencode-go" | "opencode go" | "opencode" | "go"
                )
                || matches!(&self.models.group, Filter::Provider(id) if id == "opencode-go"));
        let reserved = if setup { 36. } else { 0. }
            + if recap { 44. } else { 0. }
            + if offer_go { 36. } else { 0. };
        let usage = if !self.trial_profile
            && !self.pinned
            && matches!(self.models.page, Page::Inspect(_))
        {
            self.footer_ui.model_usage(self.deck.epoch)
        } else {
            None
        };
        let choice = self
            .models
            .show(ui, &self.deck, height - reserved, &self.config.data, usage);
        if offer_go && self.go_listing_button(ui) {
            return None;
        }
        if setup {
            let button = ui.add(
                Button::new((
                    RichText::new("Open setup guide").size(12.5),
                    Atom::grow(),
                    RichText::new("›").size(17.),
                ))
                .min_size(vec2(ui.available_width(), 29.))
                .fill(RAISED),
            );
            self.manager.watch("Model setup", &button);
            if button.clicked() {
                self.open_setup(ui.ctx());
                return None;
            }
        }
        if recap {
            ui.add(
                Label::new(
                    RichText::new(
                        "If this chat won’t fit, your current model may summarize older replies.",
                    )
                    .size(11.5)
                    .color(MUTED),
                )
                .wrap(),
            );
        }

        choice
    }
}

#[cfg(test)]
#[path = "picker_tests.rs"]
mod tests;
