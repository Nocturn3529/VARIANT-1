//! Read-only details. No model request, change, favorite, or profile writes here.
use super::*;

const UNKNOWN: &str = "—";

pub(super) fn summary(c: &Choice) -> String {
    let mut line = c.provider_name.clone();
    if let Some(n) = c.context_length {
        line += &format!("  ·  {} ctx", token_count(n));
    }
    if !c.detail.is_empty() {
        line += "  ·  ";
        line += &c.detail;
    }
    if c.vision == Some(true) {
        line += "  ·  Vision";
    }
    line
}

fn local(c: &Choice) -> bool {
    c.key.mode == "local" && c.key.provider == "local"
}

fn basename(c: &Choice) -> &str {
    c.key.model.rsplit(['/', '\\']).next().unwrap_or("")
}

// The host groups local usage by file name. Never attribute a shared basename,
// an anonymous bucket, or a cloud provider's reading to a specific local file.
fn reading<'a>(deck: &Deck, c: &Choice, usage: Option<&'a Value>) -> Option<&'a Value> {
    let rows = usage?["models"].as_array()?;
    let name = basename(c);
    if !local(c)
        || matches!(name, "" | "unknown")
        || deck
            .catalog
            .iter()
            .filter(|v| local(v) && basename(v) == name)
            .take(2)
            .count()
            != 1
    {
        return None;
    }
    let mut matches = rows
        .iter()
        .filter(|r| r["provider"] == "local" && r["model"] == name);
    let row = matches.next()?;
    (matches.next().is_none() && row["successful_requests"].as_u64()? > 0).then_some(row)
}

struct Details<'a> {
    model: &'a Choice,
    context: Option<u64>,
    usage: Option<&'a Value>,
}

impl<'a> Details<'a> {
    fn new(deck: &'a Deck, model: &'a Choice, usage: Option<&'a Value>) -> Self {
        let context = model.context_length.or_else(|| {
            let chat = deck.current()?;
            if !model.key.matches(&chat.route) || chat.usage.previous {
                return None;
            }
            chat.usage
                .window
                .or_else(|| chat.usage.latest.as_ref()?.limit)
        });
        Self {
            model,
            context,
            usage: reading(deck, model, usage),
        }
    }

    fn reasoning(&self) -> String {
        let c = self.model;
        if c.toggle {
            "On / Off".into()
        } else if !c.efforts.is_empty() {
            c.efforts
                .iter()
                .map(|s| level_name(s))
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            c.managed.unwrap_or(UNKNOWN).into()
        }
    }

    fn file(&self) -> String {
        let s = &self.model.detail;
        if local(self.model)
            && s.split_once(' ').is_some_and(|(value, unit)| {
                value.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.)
                    && matches!(unit, "B" | "KB" | "MB" | "GB" | "TB")
            })
        {
            s.to_owned()
        } else {
            UNKNOWN.into()
        }
    }

    fn metric(&self, key: &str) -> Option<f64> {
        self.usage?[key]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.)
    }
}

#[derive(Default)]
struct Search {
    query: String,
    results: Vec<usize>,
    cursor: usize,
    focus: bool,
}

pub(super) struct Inspector {
    revision: u64,
    primary: usize,
    other: Option<usize>,
    search: Option<Search>,
}

impl Inspector {
    pub(super) fn new(deck: &Deck, primary: usize, current: &Value) -> Self {
        let other = deck
            .catalog
            .iter()
            .position(|c| c.key.matches(current))
            .filter(|&i| i != primary);
        Self {
            revision: deck.catalog_revision,
            primary,
            other,
            search: None,
        }
    }

    pub(super) fn cancel_search(&mut self) -> bool {
        self.search.take().is_some()
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        height: f32,
        prefs: &Preferences,
        usage: Option<&Value>,
    ) -> bool {
        let valid = self.revision == deck.catalog_revision
            && self.primary < deck.catalog.len()
            && self.other.is_none_or(|idx| idx < deck.catalog.len());
        let back = ui
            .horizontal(|ui| {
                let back = ui.button("Back").clicked();
                if ui.available_width() >= 326. {
                    ui.label(
                        RichText::new(if self.other.is_some() {
                            "Compare models"
                        } else {
                            "Model details"
                        })
                        .strong()
                        .size(15.),
                    );
                }
                if valid && self.search.is_none() && deck.catalog.len() > 1 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(if self.other.is_some() {
                                "Change comparison"
                            } else {
                                "Compare with…"
                            })
                            .clicked()
                        {
                            self.search = Some(Search {
                                focus: true,
                                ..Search::default()
                            });
                        }
                        if self.other.is_some()
                            && ui
                                .button("Clear")
                                .on_hover_text("Remove comparison")
                                .clicked()
                        {
                            self.other = None;
                        }
                    });
                }
                back
            })
            .inner;
        if back {
            return true;
        }
        ui.separator();
        if !valid {
            ui.weak("The model list changed. Go back and inspect the model again.");
            return false;
        }
        let height = (height - 55.).max(48.);
        if let Some(search) = &mut self.search {
            if let Some(index) = search.show(ui, deck, prefs, self.primary, height) {
                self.other = Some(index);
                self.search = None;
            }
            return false;
        }
        let mut details = vec![Details::new(deck, &deck.catalog[self.primary], usage)];
        if let Some(index) = self.other {
            details.push(Details::new(deck, &deck.catalog[index], usage));
        }
        ScrollArea::vertical()
            .id_salt(("specimens", self.primary, self.other))
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                table(ui, &details, usage);
            });
        false
    }
}

impl Search {
    fn show(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        prefs: &Preferences,
        primary: usize,
        height: f32,
    ) -> Option<usize> {
        let id = Id::unique((
            "comparison search",
            &deck.active,
            deck.catalog_revision,
            primary,
        ));
        let key = |key| ui.input_mut(|input| take_key(input, Modifiers::NONE, key));
        let focused = ui.memory(|m| m.has_focus(id));
        let up = focused && key(Key::ArrowUp);
        let down = focused && key(Key::ArrowDown);
        let enter = focused && key(Key::Enter);
        if up || down {
            ui.memory_mut(|m| m.move_focus(FocusDirection::None));
        }
        let input = ui.add(
            TextEdit::singleline(&mut self.query)
                .id(id)
                .hint_text("Find a model to compare")
                .char_limit(256)
                .desired_width(f32::INFINITY),
        );
        let changed = input.changed() || self.focus;
        if self.focus {
            input.request_focus();
            self.focus = false;
        }
        if changed {
            self.results = prefs.results(&deck.catalog, &self.query, &Filter::All, &Value::Null);
            self.results.retain(|&idx| idx != primary);
            self.cursor = 0;
        }
        if self.results.is_empty() {
            ui.weak("No other matching models.");
            return None;
        }
        if up {
            self.cursor = self.cursor.saturating_sub(1);
        } else if down {
            self.cursor = (self.cursor + 1).min(self.results.len() - 1);
        }
        if enter && !changed {
            return self.results.get(self.cursor).copied();
        }
        let mut selected = None;
        let mut list = ScrollArea::vertical()
            .id_salt(("comparison list", primary))
            .max_height((height - 36.).max(40.))
            .animated(false)
            .auto_shrink([false, true]);
        if changed || up || down {
            let available = (height - 36.).max(40.);
            let start = (self.cursor + 1) as f32 * 46. - available;
            list = list.vertical_scroll_offset(start.max(0.));
        }
        ui.spacing_mut().item_spacing.y = 0.;
        list.show_rows(ui, 46., self.results.len(), |ui, rows| {
            for n in rows {
                let index = self.results[n];
                let model = &deck.catalog[index];
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 46.), Sense::hover());
                let hit = ui.interact(
                    r,
                    ui.make_persistent_id(("compare", index, deck.catalog_revision)),
                    Sense::click(),
                );
                hit.widget_info(|| {
                    WidgetInfo::selected(
                        Role::Button,
                        true,
                        self.cursor == n,
                        format!("Compare with {} · {}", model.label, model.provider_name),
                    )
                });
                let p = ui.painter();
                if hit.hovered() || hit.has_focus() || self.cursor == n {
                    p.rect_filled(r, 0., RAISED);
                }
                if self.cursor == n {
                    p.vline(
                        r.left() + 1.,
                        r.center().y - 8. ..=r.center().y + 8.,
                        (2., GREEN),
                    );
                }
                let line = r.shrink2(vec2(9., 0.));
                fit_model(
                    p,
                    line.translate(vec2(0., -9.)),
                    &model.label,
                    Some(&model.key.provider),
                    14.,
                    PAPER,
                );
                fit_font(
                    p,
                    line.translate(vec2(0., 10.)),
                    &summary(model),
                    FontId::monospace(11.),
                    MUTED,
                );
                p.hline(r.x_range(), r.bottom() - 0.5, (1., SOFT_LINE));
                if hit
                    .on_hover_text(&model.label)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    selected = Some(index);
                }
            }
        });
        selected
    }
}

fn table(ui: &mut Ui, details: &[Details<'_>], usage: Option<&Value>) {
    let pair = details.len() == 2;
    let stacked = pair && ui.available_width() < 426.;
    let gutter = if stacked { 0. } else { 111. };
    ui.spacing_mut().item_spacing.y = 0.;
    let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 78.), Sense::hover());
    let p = ui.painter();
    p.rect_filled(header, 0., INK);
    let columns = |r: Rect| {
        let mut cells = r;
        cells.min.x += gutter;
        let (left, right) = cells.split_left_right_at_fraction(if pair { 0.5 } else { 1.0 });
        [left, right]
    };
    if !stacked {
        fit_font(
            p,
            header.shrink2(vec2(9., 0.)),
            "MODEL",
            FontId::monospace(11.),
            MUTED,
        );
    }
    for (i, d) in details.iter().enumerate() {
        let r = columns(header)[i].shrink2(vec2(9., 0.));
        let c = d.model;
        let y = r.center().y;
        let badge = format!(
            "{}   /   {}",
            if i == 0 { "01" } else { "02" },
            c.key.mode.to_ascii_uppercase()
        );
        fit_font(
            p,
            r.translate(vec2(0., -22.)),
            &badge,
            FontId::monospace(11.),
            SECONDARY,
        );
        p.hline(
            r.left()..=r.left() + 12.,
            y - 10.,
            (2., if i == 0 { GREEN } else { MUTED }),
        );
        fit_model(
            p,
            r.translate(vec2(0., 3.)),
            &c.label,
            Some(&c.key.provider),
            if stacked { 14. } else { 16. },
            PAPER,
        );
        fit(p, r.translate(vec2(0., 23.)), &c.provider_name, 12., MUTED);
        ui.interact(r, ui.make_persistent_id(("specimen", i)), Sense::hover())
            .on_hover_text(format!(
                "{} · {}\n{}",
                c.label, c.provider_name, c.key.model
            ));
    }
    let mut row = |title: &str, value: &dyn Fn(&Details<'_>) -> String| {
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), if stacked { 45. } else { 34. }),
            Sense::hover(),
        );
        let p = ui.painter();
        p.hline(r.x_range(), r.top(), (1., SOFT_LINE));
        let start = r.left_center() + vec2(9., if stacked { -10. } else { 0. });
        p.text(
            start,
            Align2::LEFT_CENTER,
            title,
            FontId::monospace(11.),
            MUTED,
        );
        for (idx, d) in details.iter().enumerate() {
            let mut cell = columns(r)[idx];
            if stacked {
                cell.min.y += 17.;
            }
            let text = value(d);
            fit_font(
                p,
                cell.shrink2(vec2(9., 0.)),
                &text,
                FontId::monospace(12.),
                if text == UNKNOWN { MUTED } else { PAPER },
            );
            ui.interact(cell, ui.make_persistent_id((title, idx)), Sense::hover())
                .on_hover_text(if text == UNKNOWN {
                    "Not reported".into()
                } else {
                    text
                });
        }
    };
    if details.iter().any(|d| {
        matches!(
            d.model.key.provider.as_str(),
            "chatgpt" | "opencode-go" | "minimax" | "minimax-cn"
        )
    }) {
        row("ACCESS", &|d| d.model.access().unwrap_or(UNKNOWN).into());
    }
    row("CONTEXT", &|d| {
        d.context
            .map_or_else(|| UNKNOWN.into(), |n| format!("{} tokens", token_count(n)))
    });
    row("VISION", &|d| {
        match d.model.vision {
            Some(true) => "Yes",
            Some(false) => "No",
            None => UNKNOWN,
        }
        .into()
    });
    row("REASONING", &|d| d.reasoning());
    let has_local = details.iter().any(|d| local(d.model));
    if has_local {
        row("FILE ON DISK", &|d| d.file());
        if details.iter().any(|d| d.usage.is_some()) {
            row("GENERATION", &|d| {
                d.metric("generation_tps")
                    .map_or_else(|| UNKNOWN.into(), |n| format!("{n:.1} tok/s"))
            });
            row("FIRST TOKEN", &|d| {
                d.metric("avg_ttft_ms")
                    .map_or_else(|| UNKNOWN.into(), |n| format!("{n:.0} ms"))
            });
        }
    }
    if details.iter().any(|d| d.model.disabled_reason.is_some()) {
        row("AVAILABILITY", &|d| {
            d.model
                .disabled_reason
                .as_deref()
                .unwrap_or("Available")
                .to_string()
        });
    }
    ui.separator();
    ui.add_space(7.);
    let mut hint = String::from("—  Unreported");
    if has_local {
        hint += "   ·   RAM requirements vary with runtime and context.";
        if usage.is_none() {
            hint += "\nKeep Overview open to see measured local performance.";
        } else if !details.iter().any(|d| d.usage.is_some()) {
            hint += "\nNo matching local measurements.";
        } else if let Some(days) = usage.and_then(|v| v["days"].as_u64()).filter(|n| *n > 0) {
            hint += &format!("\nLocal averages from Overview over {days} days.");
        }
    }
    ui.add(Label::new(RichText::new(hint).size(11.5).color(MUTED)).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn comparison_keyboard_is_read_only_and_scoped_to_the_filter() {
        let ctx = Context::default();
        let mut deck = Deck::default();
        deck.catalog = crate::models::catalog(&json!({"providers":[{
            "id":"examples","mode":"cloud","models":[{"id":"A"},{"id":"B"},{"id":"C"},{"id":"D"}]
        }]}));
        let prefs = Preferences::default();
        let mut inspector = Inspector::new(&deck, 1, &Value::Null);
        inspector.search = Some(Search {
            focus: true,
            ..Default::default()
        });
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for events in [vec![], vec![key(Key::ArrowDown)], vec![key(Key::Enter)]] {
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..RawInput::default()
                },
                |ui| {
                    assert!(!inspector.show(ui, &deck, 360., &prefs, None));
                },
            );
            output.textures_delta.clear();
        }
        assert!(inspector.search.is_none());
        assert_eq!(inspector.other, Some(2));
        assert_eq!(inspector.primary, 1);
        assert!(prefs.favorites.is_empty() && prefs.recent.is_empty());
    }

    #[test]
    fn only_reported_model_values_and_unambiguous_local_measurements_are_shown() {
        let mut deck = Deck::default();
        deck.catalog = crate::models::catalog(&json!({"providers":[
            {"mode":"cloud","id":"go","supports_vision":true,"models":[
                {"id":"tiny.gguf","detail":"4.2 GB","context_length":128000,"reasoning_mandatory":true},
                {"id":"large","context_length":0,"vision":"yes"}]},
            {"mode":"local","id":"local","models":[
                {"id":"models/tiny.gguf","detail":"3.8 GB","vision":false},
                {"id":"models/other.gguf","detail":"Model unavailable","vision":true}]}
        ]}));
        let mut usage = json!({"days":30,"models":[
            {"provider":"go","model":"tiny.gguf","successful_requests":1,"generation_tps":900.0},
            {"provider":"local","model":"tiny.gguf","successful_requests":2,"generation_tps":31.2,"avg_ttft_ms":132},
            {"provider":"local","model":"other.gguf","successful_requests":0,"generation_tps":888.0}
        ]});
        let shown = |i: usize| Details::new(&deck, &deck.catalog[i], Some(&usage));
        assert_eq!(shown(0).context, Some(128000));
        assert_eq!(shown(0).reasoning(), "Always on");
        assert_eq!(shown(0).file(), UNKNOWN);
        assert!(shown(0).model.vision.is_none() && shown(0).usage.is_none());
        assert!(shown(1).context.is_none() && shown(1).model.vision.is_none());
        assert_eq!(shown(2).file(), "3.8 GB");
        assert_eq!(shown(2).metric("generation_tps"), Some(31.2));
        assert_eq!(shown(2).metric("avg_ttft_ms"), Some(132.));
        assert_eq!(shown(2).model.vision, Some(false));
        assert_eq!(shown(3).file(), UNKNOWN);
        assert!(shown(3).usage.is_none());
        usage["models"][1]["avg_ttft_ms"] = json!(-15);
        assert!(
            Details::new(&deck, &deck.catalog[2], Some(&usage))
                .metric("avg_ttft_ms")
                .is_none()
        );
        let mut duplicate = deck.catalog[2].clone();
        duplicate.key.model = "alt/tiny.gguf".into();
        deck.catalog.push(duplicate);
        assert!(reading(&deck, &deck.catalog[2], Some(&usage)).is_none());
        deck.catalog.pop();
        let duplicate = usage["models"][1].clone();
        usage["models"].as_array_mut().unwrap().push(duplicate);
        assert!(reading(&deck, &deck.catalog[2], Some(&usage)).is_none());
    }
}
