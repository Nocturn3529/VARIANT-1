use super::*;
use crate::models::{Choice, Filter, ModelKey, Pick, Preferences};
use std::path::Path;

const ROW: f32 = 44.;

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

#[derive(Default)]
enum Page {
    #[default]
    Models,
    Providers,
    Reasoning(ModelKey, Option<u64>),
}

#[derive(Default)]
pub(crate) struct Picker {
    pub query: String,
    pub prefs: Preferences,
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
            ..Self::default()
        }
    }

    pub(super) fn remember(&mut self, profile: &Path, key: ModelKey) {
        self.prefs.remember(key);
        self.results = None;
        self.write_failed = self.prefs.save(profile).is_err();
    }

    pub(super) fn open(&mut self) {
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

    fn controls(&mut self, ui: &mut Ui, catalog: &[Choice]) {
        let entry = ui.add_sized(
            [ui.available_width(), 28.],
            TextEdit::singleline(&mut self.query)
                .id(Id::unique("model-search"))
                .char_limit(256)
                .font(FontId::proportional(14.))
                .hint_text(if self.future {
                    "Choose a model for new chats"
                } else {
                    "Search models or providers"
                }),
        );
        if self.focus {
            entry.request_focus();
            self.focus = false;
        }
        if entry.changed() {
            self.highlight = None;
            self.reset = true;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            ui.spacing_mut().button_padding = vec2(7., 4.);
            for (filter, title) in [
                (Filter::All, "All"),
                (Filter::Favorites, "Favorites"),
                (Filter::Recent, "Recent"),
            ] {
                let tab = ui.selectable_label(self.group == filter, title);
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
            let width = ui.available_width().min(170.);
            let label = provider.unwrap_or("Provider");
            let response = ui.add_sized(
                [width, 24.],
                Button::selectable(provider.is_some(), format!("{label} ▾")).truncate(),
            );
            #[cfg(feature = "smoke")]
            self.targets
                .insert("Provider".into(), response.rect.center());
            if response.on_hover_text("Filter by provider").clicked() {
                self.page = Page::Providers;
            }
        });
    }

    fn providers(&mut self, ui: &mut Ui, deck: &Deck, height: f32) {
        let mut providers = std::collections::HashMap::new();
        for choice in &deck.catalog {
            let item = providers
                .entry(choice.key.provider.as_str())
                .or_insert((choice.provider_name.as_str(), 0usize));
            item.1 += 1;
        }
        let mut providers = providers.into_iter().collect::<Vec<_>>();
        providers.sort_by_key(|(id, (name, _))| (name.to_lowercase(), *id));
        ScrollArea::vertical()
            .id_salt("providers")
            .max_height(height)
            .show(ui, |ui| {
                for (id, (label, count)) in providers {
                    let active = matches!(&self.group, Filter::Provider(key) if key == id);
                    let response = ui.add_sized(
                        [ui.available_width(), 30.],
                        Button::selectable(active, format!("{label}   ·   {count}")).truncate(),
                    );
                    #[cfg(feature = "smoke")]
                    self.targets.insert(id.into(), response.rect.center());
                    if response.on_hover_text(id).clicked() {
                        self.filter(Filter::Provider(id.into()));
                    }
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
        let searching = self.focus || ui.memory(|m| m.has_focus(Id::unique("model-search")));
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
        self.controls(ui, &deck.catalog);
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
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_height(height);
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
                        match self.row(ui, deck, idx, current) {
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

    fn row(&mut self, ui: &mut Ui, deck: &Deck, idx: usize, current: &Value) -> RowAction {
        let c = &deck.catalog[idx];
        let selected = c.key.matches(current);
        let unavailable = c.unavailable(self.future, &deck.local_model);
        let controls = !self.future && (c.toggle || !c.efforts.is_empty());
        let (region, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let favorite =
            Rect::from_center_size(region.right_center() - vec2(17., 0.), vec2(28., 28.));
        let end = favorite.left() - 3.;
        let settings = Rect::from_min_max(
            pos2(end - 78., region.top() + 8.),
            pos2(end, region.bottom() - 8.),
        );
        let right = if controls || c.managed.is_some() && !self.future {
            settings.left() - 4.
        } else {
            end
        };
        let rect = Rect::from_min_max(region.min, pos2(right, region.bottom()));
        let id = Id::unique((
            "model-choice",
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
        let p = ui.painter();
        if item.hovered() || mark.hovered() || selected || active {
            p.rect_filled(
                region.shrink(1.),
                6.,
                Color32::from_gray(if selected { 39 } else { 33 }),
            );
        }
        if active || item.has_focus() {
            p.rect_stroke(
                region.shrink(1.),
                6.,
                (1., GREEN.gamma_multiply(0.65)),
                StrokeKind::Inside,
            );
        }
        if selected {
            p.rect_filled(
                Rect::from_center_size(rect.left_center() + vec2(2., 0.), vec2(2., 19.)),
                2.,
                GREEN,
            );
        }
        let name = rect.shrink2(vec2(10., 0.)).translate(vec2(0., -8.));
        fit_model(
            p,
            name,
            &c.label,
            Some(&c.key.provider),
            13.5,
            if unavailable.is_none() { PAPER } else { MUTED },
        );
        let detail = unavailable.unwrap_or(&c.provider_name);
        fit(p, name.translate(vec2(0., 17.)), detail, 11.5, MUTED);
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
            if response.hovered() {
                p.rect_filled(settings, 4., Color32::from_gray(49));
            }
            fit(
                p,
                Rect::from_min_max(settings.min + vec2(5., 0.), settings.max - vec2(19., 0.)),
                &level,
                11.5,
                if selected { PAPER } else { MUTED },
            );
            symbol(
                p,
                settings.right_center() - vec2(10., 0.),
                Icon::Chevron,
                MUTED,
            );
            response.widget_info(|| {
                WidgetInfo::labeled(Role::Button, unavailable.is_none(), "Reasoning options")
            });
            if unavailable.is_none()
                && response
                    .on_hover_text("Reasoning options")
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
            fit(p, settings, label, 11., MUTED);
            ui.interact(settings, id.with("about"), Sense::hover())
                .on_hover_text("Reasoning is controlled by this model.");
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
            Button::new(if self.future { "Cancel" } else { "Change" }).small(),
        );
        #[cfg(feature = "smoke")]
        self.targets.insert("Default".into(), button.center());
        if action.clicked() {
            let editing = !self.future;
            self.open();
            self.future = editing;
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
            let source = if deck.automatic_default {
                "Automatic"
            } else {
                "New chats"
            };
            format!("{source}   ·   {name}")
        };
        let text = Rect::from_min_max(
            bar.min + vec2(4., 0.),
            pos2(button.left() - 5., bar.bottom()),
        );
        ui.interact(text, Id::unique("model-default"), Sense::hover())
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
    ) -> Option<(usize, Pick)> {
        #[cfg(feature = "smoke")]
        {
            self.rows.clear();
            self.targets.clear();
        }
        if matches!(self.page, Page::Models) {
            let visible = ((height - 139.) / ROW)
                .floor()
                .clamp(1., deck.catalog.len().max(2) as f32);
            let chosen = self.models(ui, deck, visible * ROW, profile);
            ui.separator();
            self.default_bar(ui, deck);
            return chosen;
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
            Page::Models => {}
            Page::Providers => self.providers(ui, deck, height - 75.),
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
    pub(super) fn picker(&mut self, ui: &mut Ui) {
        let w = self.composer.width().min(468.);
        let height = (self.composer.top() - 55.).clamp(188., 424.);
        let at = pos2(self.composer.left(), self.composer.top() - 7.);
        let mut choose = None;
        let area = Area::new(Id::unique("model picker"))
            .fade_in(false)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(at)
            .order(Order::Foreground)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(Color32::from_gray(24))
                    .corner_radius(12)
                    .stroke((1., Color32::from_gray(61)))
                    .inner_margin(11)
                    .show(ui, |ui| {
                        ui.set_width(w - 24.);
                        if !self.deck.catalog_loaded {
                            let request = self.models.list_status(ui, &mut self.deck);
                            self.post(request);
                            return;
                        }
                        let mut height = height;
                        if self.config.runtime == Runtime::Native
                            && !self.models.future
                            && !matches!(self.models.page, Page::Providers)
                            && self.deck.current().is_some_and(|chat| !chat.lines.is_empty())
                        {
                            let note = ui.label(RichText::new(
                                "If this chat won’t fit, your current model may summarize older replies."
                            ).size(12.).color(MUTED));
                            height -= note.rect.height() + ui.spacing().item_spacing.y;
                        }
                        if self.config.runtime == Runtime::Native
                            && matches!(self.models.page, Page::Models)
                            && !self.deck.catalog.iter().any(|choice| choice.disabled_reason.is_none()) {
                            let button = ui.button("Set up a model…");
                            self.manager.watch("Model setup", &button);
                            if button.clicked() {
                                self.open_setup(ui.ctx());
                                return;
                            }
                            height -= button.rect.height() + ui.spacing().item_spacing.y;
                        }
                        choose = self.models.show(ui, &self.deck, height, &self.config.data);
                    });
            });
        if let Some((idx, pick)) = choose {
            let cmd = self.deck.select(idx, pick);
            self.post(cmd);
            self.menu = false;
        } else if area.response.clicked_elsewhere()
            && !self
                .model
                .contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or_default())
        {
            self.menu = false;
        }
    }
}

#[cfg(test)]
#[path = "picker_tests.rs"]
mod tests;
