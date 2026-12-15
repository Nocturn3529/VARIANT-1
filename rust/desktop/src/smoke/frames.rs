use eframe::egui::{Context, ViewportCommand, ViewportId};
#[cfg(test)]
mod covered;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Frames {
    paint: Covered,
    logic: u16,
    ui: u16,
    emitted: u8,
    last: Option<Instant>,
    hidden_reported: bool,
}

#[derive(Default)]
pub(crate) struct Covered {
    requested: Option<Instant>,
}

impl Covered {
    pub(crate) fn poll(&mut self, ctx: &Context) {
        self.poll_at(ctx, Instant::now());
    }

    fn poll_at(&mut self, ctx: &Context, now: Instant) {
        let covered = ctx.viewport_id() == ViewportId::ROOT
            && ctx.input(|input| {
                let viewport = input.viewport();
                viewport.occluded == Some(true)
                    && viewport.minimized != Some(true)
                    && !viewport.close_requested()
            });
        if !covered {
            self.requested = None;
            return;
        }
        let interval = Duration::from_millis(45);
        if let Some(previous) = self.requested
            && let Some(rest) = interval.checked_sub(now.duration_since(previous))
            && !rest.is_zero()
        {
            ctx.request_repaint_after(rest);
            return;
        }
        self.requested = Some(now);
        ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
    }
}

fn bit(flag: Option<bool>) -> char {
    match flag {
        Some(true) => '1',
        Some(false) => '0',
        None => '?',
    }
}

impl Frames {
    pub(crate) fn logic(&mut self, ctx: &Context) {
        self.paint.poll(ctx);
        self.logic = self.logic.saturating_add(1);
        self.observe(ctx, false);
    }

    pub(crate) fn ui(&mut self, ctx: &Context) {
        self.ui = self.ui.saturating_add(1);
        self.observe(ctx, self.ui == 1);
    }

    fn observe(&mut self, ctx: &Context, first_ui: bool) {
        let (focused, minimized, occluded) = ctx.input(|input| {
            let viewport = input.viewport();
            (viewport.focused, viewport.minimized, viewport.occluded)
        });
        if self.due(
            Instant::now(),
            first_ui,
            minimized == Some(true) || occluded == Some(true),
        ) {
            eprintln!(
                "Native smoke frames logic={} ui={} focused={} minimized={} occluded={}",
                self.logic,
                self.ui,
                bit(focused),
                bit(minimized),
                bit(occluded)
            );
        }
    }

    fn due(&mut self, now: Instant, first_ui: bool, hidden: bool) -> bool {
        if self.emitted >= 44 {
            return false;
        }
        if !first_ui
            && (!hidden || self.hidden_reported)
            && self
                .last
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(2))
        {
            return false;
        }
        self.hidden_reported |= hidden;
        self.last = Some(now);
        self.emitted += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_hidden_and_periodic_samples_are_bounded() {
        let mut frames = Frames::default();
        let now = Instant::now();
        assert!(frames.due(now, false, false));
        assert!(frames.due(now, true, false));
        assert!(!frames.due(now, false, false));
        assert!(frames.due(now, false, true));
        assert!(!frames.due(now + Duration::from_millis(1999), false, true));
        assert!(frames.due(now + Duration::from_secs(2), false, true));
        for n in 3..200 {
            frames.due(now + Duration::from_secs(n), false, false);
        }
        assert_eq!(frames.emitted, 44);
        assert_eq!(
            [bit(None), bit(Some(false)), bit(Some(true))],
            ['?', '0', '1']
        );
    }
}
