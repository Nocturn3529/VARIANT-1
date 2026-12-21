use super::*;

pub(super) fn busy(download: &Download) -> bool {
    matches!(
        download.phase,
        Phase::Review | Phase::Choosing | Phase::Saving | Phase::Cancelling
    )
}

fn size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KiB", bytes as f64 / 1024.),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
    }
}

fn progress(d: &Download) -> (String, Option<f32>) {
    let received = size(d.received);
    match d.total {
        Some(n) if n > 0 => (
            format!("{received} of {}", size(n)),
            Some((d.received.min(n) as f64 / n as f64) as f32),
        ),
        _ => (format!("{received} received"), None),
    }
}

pub(super) fn draw(
    ui: &mut Ui,
    guest: &mut Rect,
    tab: u64,
    all: &[Download],
    targets: &mut Targets,
) -> Option<Command> {
    let d = all.iter().find(|d| d.tab == tab)?;
    let (area, rest) = guest.split_top_bottom_at_y((guest.top() + 62.).min(guest.bottom()));
    *guest = rest;
    let mut row = sub(ui, area, ("download", d.tab, d.id));
    row.painter().rect_filled(area, 0., PANEL);
    let mut action = None;
    let mut right = area.right() - 6.;
    let mut button = |label: &str, cmd: Command| {
        let slot = Rect::from_center_size(pos2(right - 29., area.center().y), vec2(58., 25.));
        let hit = row.put(slot, Button::new(label));
        targets.watch(label, &hit);
        if hit.clicked() {
            action = Some(cmd);
        }
        right -= 62.;
    };
    let (status, fraction) = match d.phase {
        Phase::Review => {
            button("Cancel", Command::Cancel(d.id));
            button("Save…", Command::Save(d.id));
            ("Save download?".to_owned(), None)
        }
        Phase::Choosing => {
            button("Cancel", Command::Cancel(d.id));
            ("Choosing file…".into(), None)
        }
        Phase::Saving => {
            button("Cancel", Command::Cancel(d.id));
            progress(d)
        }
        Phase::Cancelling => ("Cancelling…".into(), None),
        Phase::Done | Phase::Failed | Phase::Cancelled => {
            button("Done", Command::Dismiss(d.id));
            let result = if d.phase == Phase::Done {
                "Saved locally"
            } else if d.phase == Phase::Failed {
                "Download failed"
            } else {
                "Download cancelled"
            };
            (result.to_owned(), None)
        }
    };
    let mut label = sub(
        &mut row,
        Rect::from_min_max(area.min + vec2(8., 3.), pos2(right, area.bottom() - 3.)),
        "details",
    );
    label.spacing_mut().item_spacing.y = 1.;
    for (text, ink) in [
        (d.name.as_str(), PAPER),
        (d.source.as_str(), SECONDARY),
        (
            status.as_str(),
            if d.phase == Phase::Failed {
                Color32::LIGHT_RED
            } else {
                SECONDARY
            },
        ),
    ] {
        label
            .add(Label::new(RichText::new(text).size(11.5).color(ink)).truncate())
            .on_hover_text(text);
    }
    if let Some(fraction) = fraction {
        let start = pos2(area.left(), area.bottom() - 3.);
        row.painter()
            .rect_filled(Rect::from_min_max(start, area.max), 0., EDGE);
        row.painter().rect_filled(
            Rect::from_min_size(start, vec2(area.width() * fraction, 3.)),
            0.,
            GREEN,
        );
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_does_not_assume_a_length_or_declare_success_at_total() {
        let mut item = Download {
            id: 8,
            tab: 7,
            source: "localhost".into(),
            name: "notes.txt".into(),
            phase: Phase::Saving,
            received: 2048,
            total: None,
        };
        assert_eq!(progress(&item), ("2.0 KiB received".into(), None));
        item.total = Some(0);
        assert_eq!(progress(&item).1, None);
        item.total = Some(4096);
        assert_eq!(progress(&item).1, Some(0.5));
        item.received = 4100;
        assert_eq!(progress(&item).1, Some(1.0));
        assert!(busy(&item));
    }
}
