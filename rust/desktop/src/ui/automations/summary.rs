use super::*;
use crate::automations::Run;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Filter {
    #[default]
    All,
    Enabled,
    Scheduled,
    Events,
}

impl Filter {
    pub(super) fn includes(self, task: &Task) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => task.enabled,
            Self::Scheduled => task.fields.supported(),
            Self::Events => task.fields.frequency == "webhook",
        }
    }
}

pub(super) fn filters(ui: &mut Ui, tasks: &[Task], epoch: u64, trial: bool) -> Filter {
    let id = ui.make_persistent_id(("schedule filter", epoch, trial));
    let mut current = ui
        .data(|data| data.get_temp::<Filter>(id))
        .unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        for (filter, label) in [
            (Filter::All, "All"),
            (Filter::Enabled, "Enabled"),
            (Filter::Scheduled, "Scheduled"),
            (Filter::Events, "Events"),
        ] {
            let count = tasks.iter().filter(|task| filter.includes(task)).count();
            if ui
                .selectable_value(&mut current, filter, format!("{label} ({count})"))
                .changed()
            {
                ui.data_mut(|data| data.insert_temp(id, current));
            }
        }
    });
    current
}

pub(super) fn recent(rows: &[Run], now: f64) -> String {
    let start = now - 7. * 86_400.;
    let mut count = 0;
    let mut successes = 0;
    for run in rows {
        if run.finished > 0. && (start..=now).contains(&run.finished) {
            count += 1;
            if matches!(run.status.as_str(), "ok" | "succeeded") {
                successes += 1;
            }
        }
    }
    let shown = rows.len();
    if count == 0 {
        format!("{shown} shown · No runs dated within the last 7 days")
    } else {
        let percent = (100 * successes + count / 2) / count;
        format!(
            "{shown} shown · Last 7 days in this list · {successes} of {count} succeeded ({percent}%)"
        )
    }
}
