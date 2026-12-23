use super::Config;
use eframe::egui::{Context, ViewportCommand, ViewportId};
use std::{
    fs, io,
    sync::Arc,
    time::{Duration, Instant},
};
use variant1_workbench_files::activation::{Entry, Mode, Owner, acquire};

const INTERVAL: Duration = Duration::from_millis(180);

pub(crate) fn show_root(ctx: &Context) {
    for command in [
        ViewportCommand::Visible(true),
        ViewportCommand::Minimized(false),
        ViewportCommand::Focus,
    ] {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, command);
    }
    ctx.request_repaint_of(ViewportId::ROOT);
}

impl Config {
    pub(crate) fn acquire_window(&self) -> Result<Option<Arc<Owner>>, String> {
        let mode = if self.trial {
            Mode::Trial
        } else {
            Mode::Native
        };
        if !self.trial {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .recursive(true)
                .create(&self.data)
                .map_err(|_| "Could not create the native profile.")?;
        }
        match acquire(&self.data, mode) {
            Ok(Entry::Primary(owner)) => Ok(Some(Arc::new(owner))),
            Ok(Entry::Forwarded) => Ok(None),
            Err(e) => Err(match e.kind() {
                io::ErrorKind::AlreadyExists => "This profile is open in another mode",
                io::ErrorKind::TimedOut => "The existing window did not respond. Check the desktop before reopening this profile.",
                _ => "Could not verify the desktop window for this profile. Check the profile folder and any open windows.",
            }.into()),
        }
    }
}

pub(crate) struct Focus {
    owner: Arc<Owner>,
    next: Instant,
}

impl Focus {
    pub(crate) fn new(owner: Arc<Owner>) -> Self {
        Self {
            owner,
            next: Instant::now(),
        }
    }

    pub(crate) fn poll(&mut self, ctx: &Context) -> Result<(), &'static str> {
        if ctx.viewport_id() != ViewportId::ROOT {
            return Ok(());
        }
        let now = Instant::now();
        if now >= self.next {
            self.next = now + INTERVAL;
            if !ctx.input(|i| i.viewport().close_requested()) {
                self.owner.poll(|| show_root(ctx)).map_err(|_| "Could not verify incoming window requests. Reopen the app to restore this shortcut.")?;
            }
        }
        ctx.request_repaint_after(self.next.saturating_duration_since(now));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{RawInput, ViewportEvent};
    use std::{path::Path, thread};

    fn config(root: &Path, trial: bool) -> Config {
        Config {
            trial,
            root: root.to_owned(),
            data: root.join("profile"),
            executable: root.join("host"),
        }
    }

    #[test]
    fn missing_copy_never_creates_a_profile_or_picks_another_mode() {
        let root = tempfile::tempdir().unwrap();
        let trial = config(root.path(), true);
        assert!(trial.acquire_window().is_err());
        assert!(!trial.data.exists());
    }

    #[test]
    fn regular_and_trial_windows_are_distinct_without_taking_the_host_lock() {
        for trial in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let app = config(root.path(), trial);
            if trial {
                fs::create_dir(&app.data).unwrap();
            }
            let owner = app.acquire_window().unwrap().unwrap();
            #[cfg(unix)]
            if !trial {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(&app.data).unwrap().permissions().mode() & 0o077,
                    0
                );
            }
            assert!(!app.data.join("desktop.lock").exists());
            let _backend = super::super::handshake::lock(&app.data).unwrap();
            let launch = config(root.path(), !trial).acquire_window();
            assert_eq!(
                launch.err().as_deref(),
                Some("This profile is open in another mode")
            );
            drop(owner);
            assert!(app.acquire_window().unwrap().is_some());
        }
    }

    #[test]
    fn an_acknowledged_request_restores_only_the_root_once_even_when_hidden() {
        let root = tempfile::tempdir().unwrap();
        let app = config(root.path(), false);
        let owner = app.acquire_window().unwrap().unwrap();
        let mut focus = Focus::new(owner.clone());
        let ctx = Context::default();
        let mut input = RawInput::default();
        let viewport = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
        viewport.minimized = Some(true);
        viewport.occluded = Some(true);
        let idle = ctx.run_logic(&input, |ctx| focus.poll(ctx).unwrap());
        assert!(idle.viewport_commands.is_empty());
        let client = thread::spawn(move || app.acquire_window().map(|response| response.is_none()));
        let mut closing = input.clone();
        closing
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .events
            .push(ViewportEvent::Close);
        focus.next = Instant::now();
        assert!(
            ctx.run_logic(&closing, |ctx| focus.poll(ctx).unwrap())
                .viewport_commands
                .is_empty()
        );
        let start = Instant::now();
        let mut commands = Vec::new();
        while !client.is_finished() && start.elapsed() < Duration::from_secs(4) {
            let output = ctx.run_logic(&input, |ctx| focus.poll(ctx).unwrap());
            for (id, sent) in output.viewport_commands {
                assert_eq!(id, ViewportId::ROOT);
                commands.extend(sent);
            }
            thread::sleep(Duration::from_millis(8));
        }
        assert!(client.join().unwrap().unwrap());
        assert_eq!(
            commands,
            [
                ViewportCommand::Visible(true),
                ViewportCommand::Minimized(false),
                ViewportCommand::Focus
            ]
        );
        focus.next = Instant::now();
        assert!(
            ctx.run_logic(&input, |ctx| focus.poll(ctx).unwrap())
                .viewport_commands
                .is_empty()
        );
    }
}
