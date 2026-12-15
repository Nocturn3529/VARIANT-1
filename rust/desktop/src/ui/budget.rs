use crate::deck::budget::{Budget, Counter, Status};
use eframe::egui::{Label, RichText, Ui};

fn number(n: f64) -> String {
    if n == 0. {
        "0".into()
    } else if (0.000_001..1e12).contains(&n) {
        n.to_string()
    } else {
        format!("{n:e}")
    }
}

fn line(row: &Counter) -> String {
    let value = match (row.used, row.limit) {
        (Some(used), Some(limit)) => format!("{} of {}", number(used), number(limit)),
        (Some(used), None) => number(used),
        (None, Some(limit)) => format!("Limit {} · Usage unavailable", number(limit)),
        (None, None) => return String::new(),
    };
    format!("{} · {value}", row.label)
}

pub(super) fn section(ui: &mut Ui, budget: &Budget) {
    ui.add_space(14.);
    ui.strong("Session budget");
    let message = match budget {
        Budget::Initial | Budget::Unavailable => {
            "Budget status unavailable. Select Refresh details to check again."
        }
        Budget::Checking(..) => "Checking the saved budget…",
        Budget::Invalid => "This chat’s saved budget is invalid. Changing the goal won’t fix it.",
        Budget::Stale => {
            "Budget information is out of date. Select Refresh details when the chat is idle."
        }
        Budget::Recorded(status, rows) => {
            for row in rows {
                ui.add(Label::new(line(row)).wrap());
            }
            if !rows.is_empty() {
                ui.weak("Recorded usage can include child tasks.");
            }
            match status {
                Status::Clear => "No budget hold reported.",
                Status::Reached => "A session limit has been reached.",
                Status::Held => "The saved budget is on hold. Some usage may be unmeasured.",
                Status::Child => "The chat is waiting for usage from a child task.",
            }
        }
    };
    ui.add(Label::new(RichText::new(message).weak()).wrap());
}

#[cfg(test)]
mod tests;
