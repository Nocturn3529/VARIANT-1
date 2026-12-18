mod cloud;
mod models;
mod pulse;
#[cfg(test)]
mod tests;

use crate::art::*;
use eframe::egui::*;
use serde_json::Value;

const BLUE: Color32 = Color32::from_rgb(125, 170, 231);
const VIOLET: Color32 = Color32::from_rgb(177, 152, 229);
const AMBER: Color32 = Color32::from_rgb(232, 185, 121);
const TEAL: Color32 = Color32::from_rgb(106, 191, 176);
const ROSE: Color32 = Color32::from_rgb(231, 143, 159);
const DASH: &str = "—";

pub(super) fn inference(ui: &mut Ui, data: Option<&Value>, live: bool) -> bool {
    let data = frame(data, "inference:telemetry");
    body(ui, "inference", |ui| {
        pulse::show(ui, data, live && data.is_some())
    })
}

pub(super) fn cloud(ui: &mut Ui, data: Option<&Value>, live: bool) {
    let usage = frame(data, "cloud:usage")
        .and_then(|v| v.get("cloud_usage"))
        .filter(|v| v["total"].is_object());
    body(ui, "cloud", |ui| {
        cloud::show(ui, usage, live && usage.is_some())
    });
}

pub(super) fn models(ui: &mut Ui, data: Option<&Value>, live: bool) {
    let usage = frame(data, "model:usage")
        .and_then(|v| v.get("model_usage"))
        .filter(|v| v["totals"].is_object());
    body(ui, "models", |ui| {
        models::show(ui, usage, live && usage.is_some())
    });
}

fn frame<'a>(data: Option<&'a Value>, kind: &str) -> Option<&'a Value> {
    data.filter(|v| v["type"] == kind)
}

fn body<T>(ui: &mut Ui, id: &str, render: impl FnOnce(&mut Ui) -> T) -> T {
    ui.push_id(id, |ui| {
        ui.spacing_mut().item_spacing = vec2(7., 6.);
        ui.spacing_mut().button_padding = vec2(7., 3.);
        render(ui)
    })
    .inner
}

fn field<'a>(v: &'a Value, fallback: &'a str) -> &'a str {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n >= 0.)
}

fn n(v: &Value) -> f64 {
    number(v).unwrap_or_default()
}

fn compact(x: f64) -> String {
    if x >= 1e9 {
        format!("{:.1}B", x / 1e9)
    } else if x >= 1e6 {
        format!("{:.1}M", x / 1e6)
    } else if x >= 1e4 {
        format!("{:.0}K", x / 1e3)
    } else if x >= 1e3 {
        format!("{:.1}K", x / 1e3)
    } else {
        format!("{x:.0}")
    }
}

fn count(v: &Value) -> String {
    let Some(x) = v.as_u64() else {
        return DASH.into();
    };
    let digits = x.to_string();
    let mut s = String::new();
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s
}

fn money(x: f64) -> String {
    let places = if x > 0. && x < 0.01 { 4 } else { 2 };
    format!("${x:.places$}")
}

fn price(v: &Value, status: &str) -> String {
    match (number(v), status) {
        (Some(x), "exact") => money(x),
        (Some(x), "partial" | "estimated") => format!("{}*", money(x)),
        _ => DASH.into(),
    }
}

fn line(ui: &mut Ui, label: &str, font: FontId, color: Color32) -> Response {
    ui.add(Label::new(RichText::new(label).font(font).color(color)).truncate())
        .on_hover_text(label)
}

fn caption(ui: &mut Ui, label: &str) {
    line(ui, label, FontId::proportional(11.), MUTED);
}

fn header(ui: &mut Ui, title: &str, description: &str, status: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(title).font(semibold(16.)).color(PAPER));
            ui.label(RichText::new(format!("●  {status}")).size(11.).color(color));
        });
        ui.add(Label::new(RichText::new(description).size(11.5).color(MUTED)).wrap());
    });
}

fn panel(ui: &mut Ui, draw: impl FnOnce(&mut Ui)) -> Response {
    Frame::NONE
        .fill(PANEL)
        .inner_margin(8)
        .stroke(Stroke::new(1., EDGE))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(6., 4.);
            draw(ui);
        })
        .response
}

fn section(ui: &mut Ui, caption_text: &str, title: &str, detail: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        line(ui, caption_text, FontId::monospace(10.), MUTED);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(title).font(semibold(13.)).color(PAPER));
            if !detail.is_empty() {
                ui.label(RichText::new(detail).size(11.).color(MUTED));
            }
        });
    });
}

fn empty(ui: &mut Ui, title: &str, description: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(16.);
        ui.label(RichText::new(title).font(semibold(13.)).color(SECONDARY));
        ui.label(RichText::new(description).size(11.5).color(MUTED));
        ui.add_space(16.);
    });
}

fn split(ui: &mut Ui, right_width: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    if width < 792. {
        left(ui);
        right(ui);
    } else {
        let right_width = right_width.max(width * 0.36);
        let left_width = width - right_width - ui.spacing().item_spacing.x;
        ui.horizontal_top(|ui| {
            let layout = Layout::top_down(Align::Min);
            ui.allocate_ui_with_layout(vec2(left_width, 0.), layout, left);
            ui.allocate_ui_with_layout(vec2(right_width, 0.), layout, right);
        });
    }
}

fn choice(ui: &mut Ui, title: &str, active: bool) -> Response {
    let label = RichText::new(title)
        .size(11.5)
        .color(if active { PAPER } else { MUTED });
    ui.add(
        Button::new(label)
            .selected(active)
            .stroke(Stroke::new(1., if active { EDGE } else { SOFT_LINE }))
            .fill(if active { RAISED } else { INK }),
    )
}

struct Metric {
    label: &'static str,
    value: String,
    detail: String,
    color: Color32,
    split: Option<f32>,
}

impl Metric {
    fn new(label: &'static str, value: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            detail: detail.into(),
            color: PAPER,
            split: None,
        }
    }

    fn color(mut self, color: Color32) -> Self {
        self.color = color;
        self
    }

    fn draw(&self, ui: &mut Ui) {
        let hint = format!("{}\n{}\n{}", self.label, self.value, self.detail);
        Frame::NONE
            .fill(PANEL)
            .stroke(Stroke::new(1., EDGE))
            .inner_margin(7)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.;
                let size = if ui.available_width() < 170. {
                    13.
                } else {
                    15.
                };
                caption(ui, self.label);
                line(ui, &self.value, semibold(size), self.color);
                if let Some(ratio) = self.split {
                    let rect = ui.allocate_space(vec2(ui.available_width(), 13.)).1;
                    let rect = rect.shrink2(vec2(0., 4.));
                    ui.painter().rect_filled(rect, 0., VIOLET);
                    fill(ui, rect, ratio, BLUE);
                } else {
                    caption(ui, &self.detail);
                }
            })
            .response
            .on_hover_text(hint);
    }
}

fn metrics(ui: &mut Ui, cards: &[Metric]) {
    let cols = match cards.len() {
        4 if ui.available_width() < 650. => 2,
        3 if ui.available_width() < 500. => 1,
        n => n,
    };
    for row in cards.chunks(cols) {
        ui.columns(cols, |uis| {
            for (ui, card) in uis.iter_mut().zip(row) {
                card.draw(ui);
            }
        });
    }
}

fn fill(ui: &Ui, track: Rect, fraction: f32, color: Color32) {
    if fraction > 0. {
        let mut rect = track;
        rect.set_width(track.width() * fraction.min(1.));
        ui.painter().rect_filled(rect, 0., color);
    }
}

fn track(ui: &mut Ui, ratio: f64, marker: Option<f64>, color: Color32) {
    let rect = ui.allocate_space(vec2(ui.available_width(), 11.)).1;
    let bar = rect.shrink2(vec2(0., 3.));
    ui.painter().rect_filled(bar, 0., EDGE);
    fill(ui, bar, ratio as f32, color);
    if let Some(at) = marker {
        ui.painter().vline(
            rect.left() + rect.width() * at.clamp(0., 1.) as f32,
            rect.y_range(),
            (1., PAPER),
        );
    }
}
