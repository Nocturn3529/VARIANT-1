use super::*;
use crate::widgets::fit_font;
use std::f32::consts::{FRAC_PI_2, TAU};

fn detail(status: &str) -> &'static str {
    match status {
        "exact" => "Provider-reported charge",
        "estimated" => "Verified list-price estimate",
        "partial" => "Some calls are unpriced",
        _ => "Pricing unavailable for this model",
    }
}

struct Provider<'a> {
    row: &'a Value,
    name: &'a str,
    color: Color32,
    start: f32,
    end: f32,
}

impl Provider<'_> {
    fn status(&self) -> &str {
        field(&self.row["cost_status"], "unavailable")
    }

    fn cost(&self) -> String {
        price(&self.row["cost_usd"], self.status())
    }

    fn health(&self) -> &str {
        field(
            &self.row["limits"]["health"],
            if n(&self.row["calls"]) > 0. {
                "not reported"
            } else {
                "not used"
            },
        )
    }

    fn reset(&self) -> Option<String> {
        let limits = &self.row["limits"];
        let retry = field(&limits["retry_after"], "");
        if !retry.is_empty() {
            return Some(format!("{} · retry in {retry}s", self.name));
        }
        ["requests", "tokens"]
            .into_iter()
            .map(|k| field(&limits[k]["reset"], ""))
            .find(|s| !s.is_empty())
            .map(|s| format!("{} · {s}", self.name))
    }
}

fn providers(usage: &Value) -> Vec<Provider<'_>> {
    let mut rows = usage["providers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, row)| row.is_object())
        .map(|(key, row)| Provider {
            name: field(&row["name"], key),
            color: match key.as_str() {
                "openai" => BLUE,
                "anthropic" => AMBER,
                "gemini" => VIOLET,
                "xai" => ROSE,
                "nvidia" => TEAL,
                _ => SECONDARY,
            },
            row,
            start: 0.,
            end: 0.,
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        n(&b.row["cost_usd"])
            .total_cmp(&n(&a.row["cost_usd"]))
            .then_with(|| n(&b.row["calls"]).total_cmp(&n(&a.row["calls"])))
    });
    let total = &usage["total"];
    let scale = n(&total["budget_usd"]).max(n(&total["cost_usd"]));
    if scale > 0. {
        let mut offset = 0.;
        for item in &mut rows {
            item.start = offset;
            if matches!(item.status(), "exact" | "estimated" | "partial") {
                offset = (offset + (n(&item.row["cost_usd"]) / scale) as f32).min(1.);
            }
            item.end = offset;
        }
    }
    rows
}

fn cost(total: &Value, key: &str) -> String {
    if total["calls"].as_u64() == Some(0) {
        return "$0.00".into();
    }
    price(&total[key], field(&total["cost_status"], ""))
}

fn summary(ui: &mut Ui, usage: &Value) {
    let total = &usage["total"];
    let status = field(&total["cost_status"], "unavailable");
    let budget = number(&total["budget_usd"]);
    let projected = number(&total["projected_cost_usd"]).filter(|_| status != "unavailable");
    let over = projected.zip(budget).filter(|(x, b)| x > b);
    let forecast = if let Some((x, b)) = over {
        format!("{} above budget", money(x - b))
    } else if projected.is_some() {
        "At current monthly pace".into()
    } else {
        "Insufficient priced usage".into()
    };
    let mut month = format!(
        "{} · {} calls",
        field(&usage["period"], "Current month"),
        count(&total["calls"])
    );
    let cached = n(&total["cached_prompt_tokens"]);
    if cached > 0. {
        month.push_str(&format!(" · {} cached", compact(cached)));
    }
    metrics(
        ui,
        &[
            Metric::new("Today", cost(total, "today_cost_usd"), detail(status)),
            Metric::new("This month", cost(total, "cost_usd"), month),
            Metric::new(
                "Remaining",
                number(&total["remaining_budget_usd"]).map_or_else(|| "Not set".into(), money),
                budget.map_or_else(
                    || "Monthly budget not configured".into(),
                    |x| format!("Of {} monthly budget", money(x)),
                ),
            ),
            Metric::new(
                "Projected",
                price(&total["projected_cost_usd"], status),
                forecast,
            )
            .color(if over.is_some() { AMBER } else { PAPER }),
        ],
    );
}

fn provider_list(ui: &mut Ui, rows: &[Provider<'_>], focus: &mut Option<usize>) {
    if rows.is_empty() {
        empty(
            ui,
            "No cloud activity",
            "No cloud calls recorded this month.",
        );
        return;
    }
    for (i, item) in rows.iter().enumerate() {
        let (row, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 42.), Sense::hover());
        if hit.hovered() {
            *focus = Some(i);
        }
        let p = ui.painter_at(row);
        if *focus == Some(i) {
            p.rect_filled(row, 0., RAISED);
        }
        let left = row.left() + 15.;
        p.circle_filled(row.min + vec2(6., 12.), 3., item.color);
        let cost = p.text(
            pos2(row.right() - 3., row.top() + 12.),
            Align2::RIGHT_CENTER,
            item.cost(),
            semibold(12.),
            PAPER,
        );
        fit_font(
            &p,
            Rect::from_min_max(
                pos2(left, row.top()),
                pos2(cost.left() - 5., row.top() + 24.),
            ),
            item.name,
            semibold(12.),
            SECONDARY,
        );
        let model = field(
            &item.row["last_model"],
            field(&item.row["limits"]["model"], "No request yet"),
        );
        let mut info = format!("{model} · {} calls", count(&item.row["calls"]));
        let cached = n(&item.row["cached_prompt_tokens"]);
        if cached > 0. {
            info.push_str(&format!(" · {} cached tokens", compact(cached)));
        }
        fit_font(
            &p,
            Rect::from_min_max(pos2(left, row.top() + 21.), row.max),
            &info,
            FontId::proportional(11.),
            MUTED,
        );
        hit.on_hover_text(format!(
            "{}  {}\n{info}\n{}",
            item.name,
            item.cost(),
            detail(item.status())
        ));
    }
}

fn allocation(ui: &mut Ui, total: &Value, rows: &[Provider<'_>]) {
    section(
        ui,
        "BUDGET ALLOCATION",
        "Monthly burn",
        &format!("Resets in {} days", count(&total["days_remaining"])),
    );
    let budget = number(&total["budget_usd"]).filter(|b| *b > 0.);
    let spent = cost(total, "cost_usd");
    let used = number(&total["budget_used_pct"]);
    let share = used.map_or_else(|| DASH.into(), |value| format!("{value:.1}%"));
    let width = ui.available_width();
    let side = (width * 0.42).clamp(145., 177.);
    let mut focus = None;
    let mut ring = |ui: &mut Ui, wide: bool| {
        let (area, hit) =
            ui.allocate_exact_size(vec2(if wide { side } else { width }, side), Sense::hover());
        let center = area.center();
        let radius = side * 0.405;
        let weight = side * 0.088;
        if let Some(pointer) = hit.hover_pos() {
            let delta = pointer - center;
            if (delta.length() - radius).abs() <= weight * 0.72 {
                let angle = (delta.angle() + FRAC_PI_2).rem_euclid(TAU) / TAU;
                if let Some(i) = rows.iter().position(|r| r.start <= angle && angle < r.end) {
                    let row = &rows[i];
                    focus = Some(i);
                    hit.on_hover_text_at_pointer(format!(
                        "{}  {}\n{} · {} calls",
                        row.name,
                        row.cost(),
                        detail(row.status()),
                        count(&row.row["calls"])
                    ));
                }
            }
        }
        if wide {
            ui.vertical(|ui| provider_list(ui, rows, &mut focus));
        } else {
            provider_list(ui, rows, &mut focus);
        }
        let p = ui.painter_at(area);
        p.circle_stroke(center, radius, (weight, EDGE));
        p.circle_stroke(center, radius - weight * 0.95, (1., EDGE));
        for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.end > r.start) {
            let color = if focus.is_some_and(|f| f != i) {
                row.color.gamma_multiply(0.33)
            } else {
                row.color
            };
            let span = (row.end - row.start) * TAU;
            let gap = 0.026f32.min(span / 3.);
            let steps = (span * 24.).ceil().max(2.) as usize;
            let path = (0..=steps)
                .map(|j| {
                    let angle = row.start * TAU - FRAC_PI_2
                        + gap * 0.5
                        + (span - gap) * j as f32 / steps as f32;
                    center + Vec2::angled(angle) * radius
                })
                .collect();
            p.add(Shape::line(
                path,
                Stroke::new(
                    if focus == Some(i) {
                        weight + 2.
                    } else {
                        weight
                    },
                    color,
                ),
            ));
        }
        let (tag, value) = if budget.is_some() {
            ("Used", &share)
        } else {
            ("Tracked", &spent)
        };
        p.text(
            center - vec2(0., 19.),
            Align2::CENTER_CENTER,
            tag,
            FontId::proportional(11.),
            MUTED,
        );
        p.text(center, Align2::CENTER_CENTER, value, semibold(15.), PAPER);
        if let Some(b) = budget {
            p.text(
                center + vec2(0., 20.),
                Align2::CENTER_CENTER,
                format!("{spent} / {}", money(b)),
                FontId::proportional(10.),
                SECONDARY,
            );
        }
    };
    if width >= 375. {
        ui.horizontal_top(|ui| ring(ui, true));
    } else {
        ring(ui, false);
    }
    ui.separator();
    if budget.is_some() {
        line(
            ui,
            &format!("Budget pace     Actual spend  {share}"),
            semibold(12.),
            SECONDARY,
        );
        let elapsed = number(&total["month_elapsed_pct"]);
        track(
            ui,
            used.unwrap_or_default() / 100.,
            elapsed.map(|m| m / 100.),
            BLUE,
        );
        if let Some(x) = elapsed {
            caption(
                ui,
                &format!("0%     ·     Expected today  {x:.1}%     ·     100%"),
            );
        }
    } else {
        line(
            ui,
            "Budget pace     No monthly limit",
            semibold(12.),
            SECONDARY,
        );
        track(ui, 0., None, BLUE);
        caption(ui, "Monthly budget not configured");
    }
}

fn quota(ui: &mut Ui, name: &str, limits: &Value, color: Color32) {
    let available = number(&limits["limit"])
        .filter(|limit| *limit > 0.)
        .zip(number(&limits["used"]));
    let rect = ui.allocate_space(vec2(ui.available_width(), 17.)).1;
    let p = ui.painter_at(rect);
    p.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(11.),
        MUTED,
    );
    let value = available.map_or_else(
        || "Unavailable".into(),
        |(limit, used)| format!("{} / {}", compact(used), compact(limit)),
    );
    let right = p.text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        value,
        FontId::monospace(10.),
        SECONDARY,
    );
    let bar = Rect::from_min_max(
        pos2(rect.left() + 65., rect.center().y - 2.),
        pos2(right.left() - 9., rect.center().y + 2.),
    );
    if bar.is_positive() {
        p.rect_filled(bar, 0., EDGE);
        if let Some((limit, used)) = available {
            fill(ui, bar, (used / limit) as f32, color);
        }
    }
}

fn health(ui: &mut Ui, rows: &[Provider<'_>], live: bool) {
    section(
        ui,
        "PROVIDER STATUS",
        "Limits & health",
        if live { "Live" } else { "Last reported" },
    );
    for item in rows {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("●  {}", item.name))
                    .font(semibold(12.))
                    .color(item.color),
            );
            let status = item.health();
            let color = match status {
                "throttled" => AMBER,
                "error" => ROSE,
                "operational" => TEAL,
                _ => MUTED,
            };
            ui.label(RichText::new(status).size(11.).color(color));
        });
        let limits = &item.row["limits"];
        quota(ui, "Requests", &limits["requests"], item.color);
        quota(ui, "Tokens", &limits["tokens"], item.color);
    }
    if rows.is_empty() {
        empty(
            ui,
            "Awaiting provider limits",
            "Limits appear after the first cloud response.",
        );
    }
    ui.separator();
    caption(ui, "Next limit reset");
    line(
        ui,
        &rows
            .iter()
            .find_map(Provider::reset)
            .unwrap_or_else(|| "No reset information reported".into()),
        semibold(12.),
        SECONDARY,
    );
    if rows.iter().any(|r| r.health() == "throttled") {
        line(
            ui,
            "At least one provider reported throttling.",
            FontId::proportional(11.),
            AMBER,
        );
    } else {
        caption(ui, "No throttling reported.");
    }
}

pub(super) fn show(ui: &mut Ui, data: Option<&Value>, live: bool) {
    let Some(usage) = data else {
        header(
            ui,
            "API cost & limits",
            "Cloud providers · Current billing month",
            "Waiting for cloud usage",
            MUTED,
        );
        panel(ui, |ui| {
            empty(
                ui,
                "Waiting for provider telemetry",
                "Costs and rate limits appear when reported.",
            )
        });
        return;
    };
    let rows = providers(usage);
    let issues = rows
        .iter()
        .filter(|p| matches!(p.health(), "throttled" | "error"))
        .count();
    let status = if !live {
        "Last reported usage".into()
    } else if issues == 1 {
        "1 provider issue".into()
    } else if issues > 1 {
        format!("{issues} provider issues")
    } else if n(&usage["total"]["calls"]) > 0. {
        "Provider telemetry live".into()
    } else {
        "Waiting for cloud usage".into()
    };
    header(
        ui,
        "API cost & limits",
        "Cloud providers · Current billing month",
        &status,
        if issues > 0 {
            AMBER
        } else if live && n(&usage["total"]["calls"]) > 0. {
            TEAL
        } else {
            MUTED
        },
    );
    summary(ui, usage);
    split(
        ui,
        300.,
        |ui| {
            panel(ui, |ui| allocation(ui, &usage["total"], &rows));
        },
        |ui| {
            panel(ui, |ui| health(ui, &rows, live));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_ring_respects_the_budget_and_excludes_unpriced_calls() {
        let usage = json!({"total":{"cost_usd":5.,"budget_usd":10.},"providers":{
            "a":{"cost_usd":2.,"cost_status":"estimated","limits":{"tokens":{"reset":"5m"}}},
            "b":{"cost_usd":3.,"cost_status":"exact","limits":{"retry_after":"4","health":"throttled"}},
            "c":{"calls":5,"cost_status":"unavailable"}}});
        let rows = providers(&usage);
        assert_eq!(rows[0].name, "b");
        assert_eq!(rows[0].health(), "throttled");
        assert_eq!(rows[0].reset().as_deref(), Some("b · retry in 4s"));
        assert_eq!(rows[1].reset().as_deref(), Some("a · 5m"));
        assert_eq!(rows[1].cost(), "$2.00*");
        assert_eq!(rows[2].cost(), DASH);
        assert_eq!(rows[2].start, 0.5);
        assert_eq!(rows[2].end, 0.5);
    }
}
