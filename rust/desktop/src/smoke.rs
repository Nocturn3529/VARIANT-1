mod access;
pub(crate) mod accounts;
mod attachments;
#[cfg(target_os = "macos")]
mod browser_settings;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod changes;
mod chat_actions;
mod commands;
mod console;
mod continuity;
#[cfg(target_os = "macos")]
mod dictation;
#[cfg(target_os = "macos")]
mod dock;
mod endpoints;
mod external;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod files;
#[cfg(windows)]
mod files_windows;
mod foundry;
pub(crate) mod frames;
#[cfg(all(unix, not(feature = "bundled")))]
mod google;
mod helper;
mod history;
pub(crate) mod hub;
mod keys;
mod local_models;
#[cfg(target_os = "macos")]
mod managed_image;
#[cfg(any(target_os = "windows", target_os = "linux"))]
mod managed_only;
#[cfg(target_os = "macos")]
mod managed_trace;
mod mcp;
mod messaging;
mod peers;
mod plugins;
mod preview;
mod recipes;
mod recovery;
mod removal;
mod review;
mod server;
mod setup;
#[cfg(target_os = "macos")]
mod speech;
mod summaries;
#[cfg(target_os = "macos")]
mod tab_image;
mod tool_catalog;
mod voice;
mod web_search;
mod windows;
#[cfg(windows)]
mod windows_browser;
mod workspace;
use crate::ui::Desktop;
use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, vec2};
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Smoke {
    pub(crate) frames: frames::Frames,
    dropped: Vec<PathBuf>,
    pub input: Vec<Event>,
    output: PathBuf,
    step: u8,
    first: String,
    second: String,
    target: Option<Pos2>,
    original_composer: Option<eframe::egui::Rect>,
    #[cfg(target_os = "macos")]
    expected_drop: Option<eframe::egui::Rect>,
    #[cfg(target_os = "macos")]
    wide_size: Option<eframe::egui::Vec2>,
    answer_step: usize,
    #[cfg(target_os = "macos")]
    transcription_sent: bool,
    prior_recipe: Option<crate::recipes::Panel>,
    current_recipe_pid: Option<u64>,
    review_project_for: String,
    desktop_review_ready: Option<Instant>,
    catalog_revision: u64,
    history_refresh: Option<Instant>,
    capture_started: Option<Instant>,
    #[cfg(target_os = "macos")]
    browser_settings_ready: Option<Instant>,
    mcp_port: Option<u16>,
    deadline: Option<Instant>,
}

impl Smoke {
    pub fn load() -> Option<Self> {
        let data = PathBuf::from(env::var_os("VARIANT1_NATIVE_DATA_DIR")?);
        let output = data.join("native-smoke");
        if env::var("VARIANT1_NATIVE_SMOKE").as_deref() != Ok("1")
            || !output.join("fixture").is_file()
        {
            return None;
        }
        let mcp_port = fs::read_to_string(output.join("mcp-port"))
            .ok()
            .map(|s| s.parse::<u16>().unwrap());
        let restore = env::var("VARIANT1_NATIVE_RESTORE").as_deref() == Ok("1");
        let [first, second] = if restore
            && env::var_os("VARIANT1_NATIVE_SETUP").is_none()
            && env::var_os("VARIANT1_NATIVE_SERVER").is_none()
            && env::var_os("VARIANT1_NATIVE_CHECKPOINT_RESTORE").is_none()
        {
            serde_json::from_slice::<[String; 2]>(&fs::read(output.join("owners.json")).unwrap())
                .unwrap()
        } else {
            Default::default()
        };
        Some(Self {
            first,
            second,
            step: if restore { 30 } else { 0 },
            output,
            mcp_port,
            deadline: Some(Instant::now() + Duration::from_secs(70)),
            ..Default::default()
        })
    }
    fn click(&mut self, pos: Pos2) {
        self.input.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.input.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    fn sidebar_action(&mut self, app: &Desktop, owner: &str, name: &str) -> bool {
        let choice = app.manager.targets.get(name);
        let Some(&center) = choice.or_else(|| app.manager.targets.get(owner)) else {
            return false;
        };
        if self.target.replace(center) != Some(center) {
            return false;
        }
        self.target = None;
        self.click(center);
        choice.is_some()
    }

    fn capture_ready(&mut self) -> bool {
        let started = self.capture_started.get_or_insert_with(Instant::now);
        if started.elapsed() < Duration::from_millis(300) {
            return false;
        }
        self.capture_started = None;
        true
    }

    fn snapshot(&self, ctx: &Context, name: &str) {
        let path = self.output.join(format!("{name}.png"));
        let tab_preview = matches!(name, "tab-image" | "managed-image");
        ctx.request_screenshot(move |pixels| {
            image::save_buffer(
                &path,
                pixels.as_raw(),
                pixels.width() as u32,
                pixels.height() as u32,
                image::ColorType::Rgba8,
            )
            .expect("capture disposable native window");
            if tab_preview {
                preview::record(path);
            }
        });
    }

    fn manage(&mut self, app: &Desktop, ctx: &Context, folder: &str) {
        assert_eq!(app.deck.active, self.first);
        let item = app
            .deck
            .sessions
            .iter()
            .find(|s| s.id == self.second)
            .unwrap();
        let state = &app.deck.library;
        if let Some(edit) = &state.edit {
            assert_eq!(edit.original.id, self.second);
            assert!(
                edit.error.is_empty(),
                "Chat change rejected at step {}",
                self.step
            );
            if edit.busy() {
                return;
            }
        }
        let mut hit: Option<String> = None;
        match self.step {
            40 | 44 | 46 | 48 | 50 if state.edit.is_none() => {
                if self.step >= 44 {
                    assert_eq!(item.title, "Violet notes");
                }
                if self.step >= 46 {
                    assert!(item.pinned);
                }
                assert_eq!(item.archived, self.step == 48);
                if !self.sidebar_action(app, &self.second.clone(), "Manage chat") {
                    return;
                }
            }
            41 => hit = Some("Name".into()),
            42 => {
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: eframe::egui::Key::A,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::COMMAND,
                    });
                }
                self.input.push(Event::Text("Violet notes".into()));
            }
            43 if state
                .edit
                .as_ref()
                .is_some_and(|e| e.title == "Violet notes") =>
            {
                hit = Some("Rename".into())
            }
            45 => hit = Some("Pin".into()),
            47 | 49 => hit = Some("Archive".into()),
            51 => hit = Some("Folder".into()),
            52 => self.input.push(Event::Text(folder.into())),
            53 if state.edit.as_ref().is_some_and(|e| e.root == folder) => {
                self.snapshot(ctx, "manage")
            }
            54 if self.output.join("manage.png").exists() => hit = Some("Apply".into()),
            55 if state.edit.is_none() && item.root == folder => hit = Some("Search".into()),
            56 => self.input.push(Event::Text("indigo".into())),
            57 if state.query == "indigo" && !state.searching() => {
                assert_eq!(state.snippets.len(), 1);
                assert!(state.snippets[&self.second].contains("indigo"));
                assert!(
                    app.deck
                        .sessions
                        .iter()
                        .find(|s| s.id == self.first)
                        .unwrap()
                        .root
                        .is_empty()
                );
                self.snapshot(ctx, "search");
            }
            58 if self.output.join("search.png").exists() => self.key(eframe::egui::Key::Escape),
            59 if state.query.is_empty() && state.snippets.is_empty() => {
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return;
            }
            _ => return,
        }
        if let Some(label) = hit {
            let Some(center) = app.manager.targets.get(&label) else {
                return;
            };
            if self.target.replace(*center) != Some(*center) {
                return;
            }
            self.click(*center);
            self.target = None;
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
    fn key(&mut self, key: eframe::egui::Key) {
        for pressed in [true, false] {
            self.input.push(Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
    }

    fn catalog(&mut self, app: &mut Desktop, ctx: &Context) {
        let picker = &app.models;
        let is_amber = |key: &crate::models::ModelKey| {
            key.model == "restart-amber" && key.provider == "custom-restart-test"
        };
        let mut hit = None;
        match self.step {
            60 if self.output.join("models.png").exists() => {
                assert!(app.deck.catalog.len() >= 403);
                assert!(picker.rows.len() < 12);
                hit = Some("Provider");
            }
            61 => hit = Some("custom-restart-test"),
            62 if !picker.rows.is_empty() => {
                self.key(eframe::egui::Key::ArrowDown);
            }
            63..=72 => self.key(eframe::egui::Key::ArrowDown),
            73 if picker.rows.first().is_some_and(|(idx, _)| *idx > 0) => {
                self.input.push(Event::Text("reStart ambeR".into()));
            }
            74 if picker.rows.len() == 1 => {
                assert!(is_amber(&app.deck.catalog[picker.rows[0].0].key));
                hit = Some("star-restart-amber");
            }
            75 if picker.prefs.favorites.iter().any(is_amber) => hit = Some("Favorites"),
            76 if picker.rows.len() == 1 => self.snapshot(ctx, "favorites"),
            77 if self.output.join("favorites.png").exists() => {
                self.key(eframe::egui::Key::Enter);
                self.step = 4;
                return;
            }
            80 if app.menu && !picker.rows.is_empty() => {
                assert!(picker.prefs.recent.first().is_some_and(is_amber));
                hit = Some("Recent");
            }
            81 if picker.rows.len() == 1 => hit = Some("Default"),
            82 if picker.rows.len() > 1 => {
                self.input.push(Event::Text("test indigo".into()));
            }
            83 if picker.rows.len() == 1 => {
                assert_eq!(
                    app.deck.catalog[picker.rows[0].0].key.model,
                    "restart-indigo"
                );
                self.snapshot(ctx, "default");
            }
            84 if self.output.join("default.png").exists() => {
                self.key(eframe::egui::Key::Enter);
            }
            85 if app.deck.ready() && !app.menu => {
                assert_eq!(app.deck.default_model["model"], "restart-indigo");
                assert_eq!(app.deck.default_model["provider"], "custom-restart-test");
                assert_eq!(app.deck.current().unwrap().route["model"], "restart-amber");
                assert!(picker.prefs.recent.first().is_some_and(is_amber));
                app.change(None);
                self.step = 8;
                return;
            }
            _ => return,
        }
        if let Some(target) = hit {
            let Some(pos) = picker.targets.get(target) else {
                return;
            };
            if self.target.replace(*pos) != Some(*pos) {
                return;
            }
            self.click(*pos);
            self.target = None;
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
    fn automations(&mut self, app: &mut Desktop, ctx: &Context) {
        let tasks = &app.tasks;
        assert!(
            tasks.error.is_empty(),
            "Automation rejected at step {}. {}",
            self.step,
            tasks.error
        );
        if tasks.busy() || (tasks.open && !tasks.loaded) {
            return;
        }
        let form = tasks.editor.as_ref();
        let stage = env::var("VARIANT1_NATIVE_WORKER_REVIEW").unwrap_or_default();
        let mut hit = None;
        let mut next = self.step + 1;
        match self.step {
            90 | 110 => hit = Some("Automations"),
            91 if tasks.open && tasks.tasks.is_empty() => hit = Some("New automation"),
            92 if form.is_some() => hit = Some("Automation name"),
            93 => self.input.push(Event::Text("Morning notes".into())),
            94 if form.is_some_and(|e| e.fields.name == "Morning notes") => {
                hit = Some("Instructions")
            }
            95 => self.input.push(Event::Text(
                "Summarize the notes and list any open questions.".into(),
            )),
            96 if form.is_some_and(|e| e.fields.prompt.starts_with("Summarize")) => {
                let draft = form.unwrap();
                assert!(draft.model.contains("restart-amber") && !draft.enable);
                self.snapshot(ctx, "schedule");
            }
            97 if self.output.join("schedule.png").is_file() => hit = Some("Confirm automation"),
            98 if form.is_none() && tasks.tasks.len() == 1 => {
                assert!(!tasks.tasks[0].enabled);
                hit = Some("Edit automation");
            }
            99 if form.is_some() => hit = Some("Automation name"),
            100 => {
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: eframe::egui::Key::A,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::COMMAND,
                    });
                }
                self.input.push(Event::Text("Daily summary".into()));
            }
            101 if form.is_some_and(|e| e.fields.name == "Daily summary") => {
                hit = Some("Confirm automation")
            }
            102 if form.is_none()
                && tasks
                    .tasks
                    .first()
                    .is_some_and(|t| t.fields.name == "Daily summary") =>
            {
                assert!(!tasks.tasks[0].enabled);
                if stage == "create" {
                    fs::write(self.output.join("worker-task"), &tasks.tasks[0].id).unwrap();
                }
                self.snapshot(ctx, "automations");
            }
            103 if self.output.join("automations.png").is_file() => hit = Some("Run history"),
            104 if tasks.history && tasks.runs.is_empty() => hit = Some("Close automations"),
            105 if !tasks.open => {
                assert_eq!(app.deck.active, self.first);
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return;
            }
            106 | 109 if tasks.review.is_some() => {
                let preview = tasks.review.as_ref().unwrap().preview.as_ref().unwrap();
                assert!(!preview.native);
                assert_eq!(
                    preview.rows,
                    [
                        ("Last accepted", "Build", 1),
                        ("Python now", "Explore", 2),
                        ("After approval", "Explore", 2)
                    ]
                );
                if self.step == 106 {
                    if !self.capture_ready() {
                        return;
                    }
                    self.snapshot(ctx, "category-review");
                } else {
                    hit = Some("Confirm automation");
                    next = 113;
                }
            }
            107 if self.output.join("category-review.png").exists() => {
                hit = Some("Cancel automation");
            }
            108 if tasks.review.is_none() => {
                assert!(tasks.tasks[0].can_review());
                hit = Some("Review category");
            }
            111 if tasks.open && tasks.tasks.len() == 1 => {
                assert_eq!(app.deck.active, self.second);
                let task = &tasks.tasks[0];
                assert_eq!(task.fields.name, "Daily summary");
                assert!(!task.enabled && task.model.contains("restart-amber"));
                match stage.as_str() {
                    "review" => {
                        assert!(task.can_review());
                        hit = Some("Review category");
                        next = 106;
                    }
                    "verify" => {
                        assert!(!task.needs_review);
                        hit = Some("Run history");
                        next = 114;
                    }
                    _ => hit = Some("Run now"),
                }
            }
            112 if tasks
                .confirm
                .as_ref()
                .is_some_and(|(a, _)| *a == crate::automations::Action::Run) =>
            {
                hit = Some("Confirm automation")
            }
            113 if stage == "review" && tasks.review.is_none() && !tasks.tasks[0].needs_review => {
                assert!(!tasks.tasks[0].enabled && tasks.notice.contains("confirmed"));
                hit = Some("Run history");
            }
            113 if tasks.confirm.is_none() && tasks.notice.contains("accepted") => {
                hit = Some("Run history")
            }
            114 if tasks.history && tasks.runs.is_empty() => {
                if self
                    .history_refresh
                    .is_none_or(|time| time.elapsed() > Duration::from_millis(300))
                {
                    self.history_refresh = Some(Instant::now());
                    app.tasks.refresh();
                }
                return;
            }
            114 if tasks.history => {
                assert_eq!(tasks.runs.len(), 1);
                let run = &tasks.runs[0];
                assert_eq!(run.task, tasks.tasks[0].id);
                assert_eq!(run.status, "ok");
                assert!(run.summary.contains("Amber notes only"));
                hit = Some("Schedules");
            }
            115 if !tasks.history => {
                assert!(!tasks.tasks[0].enabled);
                assert_eq!(app.deck.current().unwrap().lines.len(), 2);
                if matches!(stage.as_str(), "pin" | "review") {
                    hit = Some("Close automations");
                    next = 118;
                } else {
                    hit = Some("Delete");
                }
            }
            116 if tasks
                .confirm
                .as_ref()
                .is_some_and(|(a, _)| *a == crate::automations::Action::Remove) =>
            {
                hit = Some("Confirm automation")
            }
            117 if tasks.confirm.is_none() && tasks.tasks.is_empty() => {
                hit = Some("Close automations")
            }
            118 if !tasks.open => {
                app.change(Some(&self.first));
                self.step = 32;
                return;
            }
            _ => return,
        }
        if let Some(label) = hit {
            let Some(center) = app.manager.targets.get(label) else {
                return;
            };
            if self.target.replace(*center) != Some(*center) {
                return;
            }
            self.click(*center);
            self.target = None;
        }
        self.step = next;
        eprintln!("Native smoke step {}", self.step);
    }

    fn desktop_status(&mut self, app: &Desktop, ctx: &Context) {
        assert_eq!(app.deck.active, self.first);
        let action = match self.step {
            120 => "Settings",
            121 if app.settings.open => "Desktop control",
            122 if app.settings.disabled() => "Refresh desktop status",
            123 if app.settings.disabled() => {
                self.snapshot(ctx, "desktop-status");
                self.step += 1;
                return;
            }
            124 if self.output.join("desktop-status.png").is_file() => "Close settings",
            125 if !app.settings.open => {
                if self.target.replace(app.model.center()) != Some(app.model.center()) {
                    return;
                }
                self.target = None;
                self.click(app.model.center());
                self.step = 2;
                eprintln!("Native smoke step {}", self.step);
                return;
            }
            _ => return,
        };
        let Some(&center) = app.manager.targets.get(action) else {
            return;
        };
        if self.target.replace(center) != Some(center) {
            return;
        }
        self.click(center);
        self.target = None;
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }

    fn runtime(&mut self, app: &mut Desktop, ctx: &Context) {
        assert_eq!(app.deck.active, self.first);
        let Some(chat) = app.deck.current() else {
            return;
        };
        let last = chat.usage.latest.as_ref();
        let again = "Count the notes again.";
        let hit = match self.step {
            130 if last.is_some() && app.deck.can_toggle_mutation() => {
                assert_eq!(last.unwrap().tokens, 62368);
                assert_eq!(last.unwrap().limit, Some(1048576));
                assert!(!chat.mutation.enabled());
                Some("Context")
            }
            131 if app.manager.targets.contains_key("Refresh usage") => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "runtime");
                None
            }
            132 if self.output.join("runtime.png").is_file() => Some("Close Context usage"),
            133 => Some("Chat draft"),
            134 => {
                self.input.push(Event::Text(again.into()));
                None
            }
            135 if chat.draft == again => {
                self.click(app.send.center());
                None
            }
            136 if chat.pending.is_none()
                && chat.lines.len() == 4
                && last.is_some_and(|v| v.tokens == 4354)
                && app.deck.can_toggle_mutation() =>
            {
                assert_eq!(chat.lines[3].text, "One amber note.");
                assert_eq!(last.unwrap().remaining(), Some(1044222));
                assert!(!chat.mutation.enabled());
                Some("Mutation")
            }
            137 if chat.mutation.enabled() && app.deck.can_toggle_mutation() => {
                app.change(None);
                self.step = 8;
                return;
            }
            140 if app.deck.can_toggle_mutation() => {
                assert!(chat.mutation.enabled());
                assert_eq!(chat.lines[3].text, "One amber note.");
                Some("Mutation")
            }
            141 if app.deck.can_toggle_mutation() && !chat.mutation.enabled() => {
                self.step = 33;
                return;
            }
            _ => return,
        };
        if let Some(action) = hit {
            let Some(&center) = app.manager.targets.get(action) else {
                return;
            };
            if self.target.replace(center) != Some(center) {
                return;
            }
            self.target = None;
            self.click(center);
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }

    fn turns(&mut self, app: &Desktop, ctx: &Context) {
        use crate::{deck::turns::Pause, goals::Status};
        assert_eq!(app.deck.active, self.first);
        let Some(c) = app.deck.current() else { return };
        let state = &c.controls;
        let rows = &state.items;
        let typing = app.composer.left_top() + vec2(60., 22.);
        let goal = c.goals.current.as_ref();
        let end = |text: &str| {
            c.pending.is_none() && c.lines.last().is_some_and(|line| line.text == text)
        };
        let first = "Hold the first answer.";
        let steer = "Prioritize amber.";
        let remove = "Remove this before continuing.";
        let later = "Follow with indigo.";
        let second = "Hold until stopped.";
        let parked = "Continue this note.";
        let objective = "Check the notes.";
        let button = match self.step {
            150 if state.ready() && c.goals.synced && !c.goals.waiting() => {
                assert!(goal.is_none());
                self.click(typing);
                None
            }
            151 | 155 | 161 | 164 | 172 | 175 => {
                let input = match self.step {
                    151 => first,
                    155 => remove,
                    161 => later,
                    164 => steer,
                    172 => second,
                    _ => parked,
                };
                self.input.push(Event::Text(input.into()));
                None
            }
            152 if c.draft == first => {
                self.click(app.send.center());
                None
            }
            153 if self.output.join("waiting-paused").exists() => Some("Pause"),
            154 if state.pause == Pause::Pausing && state.ready() => Some("Queue"),
            156 if c.draft == remove => Some("Queue follow-up"),
            157 if state.ready() && rows.len() == 1 && rows[0].text == remove => Some("Queue · 1"),
            158 => Some("Remove"),
            159 if state.ready() && rows.is_empty() => Some("Close Message queue"),
            160 if state.ready() && rows.is_empty() => Some("Queue"),
            162 if c.draft == later => Some("Queue follow-up"),
            163 if state.ready() && rows.len() == 1 => {
                assert!(rows[0].follow_up);
                Some("Steer")
            }
            165 if c.draft == steer => Some("Send steering message"),
            166 if state.ready() && rows.len() == 2 => {
                assert!(!rows[1].follow_up);
                fs::write(self.output.join("release-paused"), []).unwrap();
                None
            }
            167 if state.pause == Pause::Paused => Some("Queue · 2"),
            168 if app.manager.targets.contains_key("Remove") => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "queue");
                None
            }
            169 if self.output.join("queue.png").is_file() => Some("Close Message queue"),
            170 if self.output.join("queue.png").is_file() => Some("Resume"),
            171 if end("Indigo next.") && rows.is_empty() && c.lines.len() == 8 => {
                assert_eq!(c.lines[4].text, steer);
                assert_eq!(c.lines[6].text, later);
                self.click(typing);
                None
            }
            173 if c.draft == second => {
                self.click(app.send.center());
                None
            }
            174 if self.output.join("waiting-cancelled").exists() && c.pending.is_some() => {
                Some("Queue")
            }
            176 if c.draft == parked => Some("Queue follow-up"),
            177 if state.ready() && rows.len() == 1 => {
                self.click(app.send.center());
                None
            }
            178 if c.pending.is_none() && rows.len() == 1 && rows[0].state == "parked" => {
                fs::write(self.output.join("release-cancelled"), []).unwrap();
                None
            }
            179 if rows.len() == 1 => Some("Queue · 1"),
            180 => Some("Continue"),
            181 if end("Continued once.") && rows.is_empty() => Some("Close Message queue"),
            182 if end("Continued once.") && rows.is_empty() && c.goals.synced => {
                if c.draft.is_empty() {
                    if ctx.memory(|m| {
                        m.has_focus(eframe::egui::Id::unique(("draft", &app.deck.active)))
                    }) {
                        self.input.push(Event::Text("/goal".into()));
                    } else {
                        self.click(typing);
                    }
                    return;
                }
                assert_eq!(c.draft, "/goal");
                Some("Review goal draft")
            }
            183 => Some("Objective"),
            184 => {
                self.input.push(Event::Text(objective.into()));
                None
            }
            185 if c.goals.objective == objective => Some("Budget"),
            186 => {
                self.input.push(Event::Text("200".into()));
                None
            }
            187 if c.goals.budget == "200" => Some("Start goal"),
            188 if end("All checked.") && goal.is_some_and(|g| g.status == Status::Budget) => {
                let g = goal.unwrap();
                assert_eq!(g.objective, objective);
                assert_eq!(g.used, 322);
                assert_eq!(g.budget, Some(200));
                assert_eq!(c.lines.iter().filter(|r| r.text == parked).count(), 1);
                self.snapshot(ctx, "goal");
                None
            }
            189 if self.output.join("goal.png").is_file() => Some("Close Chat goal"),
            190 if self.output.join("goal.png").is_file() => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return;
            }
            191 if c.goals.synced && goal.is_some_and(|g| g.status == Status::Budget) => {
                assert!(end("All checked."));
                assert!(rows.is_empty());
                Some("Current goal")
            }
            192 => Some("Clear"),
            193 => Some("Clear goal"),
            194 if c.goals.synced && goal.is_none() && !c.goals.waiting() => {
                assert!(end("All checked."));
                self.step = 33;
                return;
            }
            _ => return,
        };
        if let Some(name) = button {
            let Some(&center) = app.manager.targets.get(name) else {
                return;
            };
            if self.target.replace(center) != Some(center) {
                return;
            }
            self.target = None;
            self.click(center);
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }

    pub fn tick(&mut self, app: &mut Desktop, ctx: &Context) {
        if let Some(failure) = &app.failure {
            panic!("Smoke startup failed. {failure}")
        }
        assert!(
            self.deadline.is_some_and(|time| Instant::now() < time),
            "Native smoke timed out at step {}",
            self.step
        );
        ctx.request_repaint_after(Duration::from_millis(45));
        if !self.input.is_empty() || ctx.will_discard() {
            return;
        }
        #[cfg(target_os = "macos")]
        if env::var("VARIANT1_NATIVE_TAB_IMAGE").as_deref() == Ok("1") && self.tab_image(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_CHECKPOINT_RESTORE").as_deref() == Ok("1") && self.step != 22 {
            self.checkpoint_restore(app, ctx);
            return;
        }
        if self.step != 22
            && let Ok(port) = env::var("VARIANT1_NATIVE_SERVER")
        {
            self.existing_server(
                app,
                ctx,
                port.parse()
                    .expect("Server fixture requires a loopback port"),
            );
            return;
        }
        if env::var("VARIANT1_NATIVE_HISTORY").as_deref() == Ok("1") && self.step != 22 {
            self.history_pages(app, ctx);
            return;
        }
        if env::var("VARIANT1_NATIVE_SETUP").as_deref() == Ok("1") && self.step != 22 {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            if env::var("VARIANT1_NATIVE_MANAGED_ONLY").as_deref() == Ok("1") {
                self.managed_only(app, ctx);
                return;
            }
            if env::var("VARIANT1_NATIVE_EXTERNAL_CONTEXT").as_deref() == Ok("1") {
                self.external_context(app, ctx);
            } else if env::var("VARIANT1_NATIVE_PLUGIN_REVIEW").as_deref() == Ok("1") {
                self.plugin_review(app, ctx);
            } else if env::var("VARIANT1_NATIVE_REMOVAL").as_deref() == Ok("1") {
                self.removal(app, ctx);
            } else if env::var("VARIANT1_NATIVE_SEARCH_CHOICES").as_deref() == Ok("1") {
                self.search_settings(app, ctx);
            } else if hub::enabled() {
                self.model_library(app, ctx);
            } else {
                self.setup(app, ctx);
            }
            return;
        }
        #[cfg(windows)]
        if self.step == 14
            && self.output.join("conversation.png").is_file()
            && let Ok(port) = env::var("VARIANT1_NATIVE_WINDOWS_BROWSER")
        {
            self.windows_browser(app, ctx, port.parse().unwrap());
            return;
        }
        if env::var("VARIANT1_NATIVE_CHAT_ACTIONS").as_deref() == Ok("1")
            && self.chat_actions(app, ctx)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_WINDOWS").as_deref() == Ok("1") && self.chat_windows(app, ctx)
        {
            return;
        }
        #[cfg(target_os = "macos")]
        if env::var("VARIANT1_NATIVE_DICTATION").as_deref() == Ok("1") && self.dictation(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_SUMMARIES").as_deref() == Ok("1") && self.summaries(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_RECIPES").as_deref() == Ok("1") && self.recipes(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_VOICE_SETTINGS").as_deref() == Ok("1")
            && self.voice_settings(app, ctx)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_ENGINE").as_deref() == Ok("1") && self.engine(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_LOCAL_MODELS").as_deref() == Ok("1")
            && self.local_models(app, ctx)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_COMMANDS").as_deref() == Ok("1") && self.commands(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_REPLY_RECOVERY").as_deref() == Ok("prepare") && self.step == 0
        {
            if app.deck.ready() {
                self.fixture_root();
                fs::write(self.output.join("ready"), b"prepared").unwrap();
                self.step = 22;
            }
            return;
        }
        if env::var("VARIANT1_NATIVE_REPLY_RECOVERY").as_deref() == Ok("1")
            && self.reply_recovery(app, ctx)
        {
            return;
        }
        if access::enabled() && self.access(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_ATTACHMENTS").as_deref() == Ok("1")
            && self.attachments(app, ctx)
        {
            return;
        }
        #[cfg(all(unix, not(feature = "bundled")))]
        if google::enabled() && self.google_account(app, ctx) {
            return;
        }
        if workspace::enabled() && self.workspace_account(app, ctx) {
            return;
        }
        if endpoints::enabled() && self.custom_endpoints(app, ctx) {
            return;
        }
        if keys::enabled() && self.provider_keys(app, ctx) {
            return;
        }
        if foundry::enabled() && self.foundry(app, ctx) {
            return;
        }
        if let Some(helper) = helper::selected()
            && self.helper(app, ctx, helper)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_ACCOUNTS").as_deref() == Ok("1") && self.accounts(app, ctx) {
            return;
        }
        #[cfg(target_os = "macos")]
        if env::var("VARIANT1_NATIVE_DOCK").as_deref() == Ok("1") && self.docking(app, ctx) {
            return;
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if env::var("VARIANT1_NATIVE_CHANGES").as_deref() == Ok("1") && self.changes(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_TERMINAL").as_deref() == Ok("1") && self.terminal(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_MESSAGING").as_deref() == Ok("1") && self.messaging(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_PEERS").as_deref() == Ok("1") && self.peers(app, ctx) {
            return;
        }
        if env::var("VARIANT1_NATIVE_CONTINUITY").as_deref() == Ok("1") && self.continuity(app, ctx)
        {
            return;
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if env::var("VARIANT1_NATIVE_FILES").as_deref() == Ok("1") && self.files(app, ctx) {
            return;
        }
        if let Some(port) = self.mcp_port
            && self.mcp_grant(app, ctx, port)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("patch-review")
            && self.patch_review(app, ctx)
        {
            return;
        }
        if env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("desktop-review")
            && self.desktop_review(app, ctx)
        {
            return;
        }
        let catalog = env::var_os("VARIANT1_NATIVE_CATALOG").is_some();
        let runtime = env::var("VARIANT1_NATIVE_RUNTIME").as_deref() == Ok("1");
        let turns = env::var_os("VARIANT1_NATIVE_TURNS").is_some();
        #[cfg(target_os = "macos")]
        if env::var_os("VARIANT1_NATIVE_SPEECH").is_some() && self.speech_check(app, ctx) {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Ok(probe @ ("browser-selection" | "managed-browser")) =
            env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref()
            && self.browser_settings(app, ctx, probe == "managed-browser")
        {
            return;
        }
        if self.step >= 200 {
            self.tool_catalog(app, ctx);
            return;
        }
        if self.step >= 150 {
            self.turns(app, ctx);
            return;
        }
        if self.step >= 130 {
            self.runtime(app, ctx);
            return;
        }
        if self.step >= 120 {
            self.desktop_status(app, ctx);
            return;
        }
        if self.step >= 90 {
            self.automations(app, ctx);
            return;
        }
        if self.step >= 60 {
            self.catalog(app, ctx);
            return;
        }
        if self.step >= 40 {
            self.manage(app, ctx, &env::var("VARIANT1_NATIVE_MANAGE").unwrap());
            return;
        }
        if env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("questions")
            && app.deck.questions.pending(&app.deck.active)
        {
            if self.answer_step == 0 {
                self.snapshot(ctx, "questions");
                self.answer_step += 1;
                return;
            }
            let labels = ["Pocket", "Next", "Notes", "Sketches", "Submit", "Skip"];
            if (self.step == 7 && self.answer_step > 5) || self.answer_step > labels.len() {
                return;
            }
            let label = labels[self.answer_step - 1];
            let Some((_, pos)) = app
                .deck
                .questions
                .buttons
                .iter()
                .find(|(item, _)| item == label)
            else {
                return;
            };
            if self.target.replace(*pos) != Some(*pos) {
                return;
            }
            self.click(*pos);
            self.target = None;
            self.answer_step += 1;
            return;
        }
        let chat = app.deck.current();
        #[cfg(target_os = "macos")]
        let agent_browser =
            env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("agent-browser");
        let second = self.step >= 8;
        let model = if second {
            "restart-indigo"
        } else {
            "restart-amber"
        };
        let prompt = if second {
            "Keep the indigo notebook in this conversation."
        } else {
            "Keep the amber notebook in this conversation."
        };
        let answer = if second {
            "The indigo notebook is here."
        } else {
            "The amber notebook is here."
        };
        match self.step {
            0 if app.deck.ready() && app.deck.catalog.iter().any(|m| m.key.model == model) => {
                self.first = app.deck.active.clone();
                self.snapshot(ctx, "welcome");
            }
            1 if self.output.join("welcome.png").is_file() => {
                if env::var("VARIANT1_NATIVE_DESKTOP_STATUS").as_deref() == Ok("1") {
                    assert_eq!(env::var("VARIANT1_CUA_DRIVER").unwrap(), "disabled");
                    self.step = 120;
                    return;
                }
                self.click(app.model.center());
            }
            2 if app.menu => {
                self.snapshot(ctx, "models");
                if catalog {
                    self.step = 60;
                    return;
                }
            }
            3 | 8
                if app.deck.ready()
                    && app.deck.catalog.iter().any(|m| m.key.model == model)
                    && self.output.join("models.png").is_file() =>
            {
                if second {
                    assert_ne!(app.deck.active, self.first);
                    self.second = app.deck.active.clone();
                    if catalog {
                        assert_eq!(chat.unwrap().route["model"], "restart-indigo");
                    }
                }
                if !app.menu {
                    self.click(app.model.center());
                    return;
                }
                if app.models.query.is_empty() {
                    self.input.push(Event::Text(model.to_owned()));
                    return;
                }
                assert_eq!(app.models.query, model);
                let Some((_, rect)) = app.models.rows.iter().find(|(idx, _)| {
                    let choice = &app.deck.catalog[*idx];
                    choice.key.model == model && choice.key.provider == "custom-restart-test"
                }) else {
                    return;
                };
                let target = rect.center();
                if self.target.replace(target) != Some(target) {
                    return;
                }
                self.click(target);
                self.target = None;
            }
            4 | 9
                if !app.menu
                    && app.deck.ready()
                    && chat.is_some_and(|c| c.route["model"] == model) =>
            {
                self.click(app.composer.left_top() + vec2(65., 23.));
            }
            5 | 10 => self.input.push(Event::Text(prompt.to_owned())),
            6 | 11 if chat.is_some_and(|c| c.draft == prompt) => self.click(app.send.center()),
            7 | 12
                if chat.is_some_and(|c| {
                    c.pending.is_none()
                        && c.lines.len() == 2
                        && c.lines[0].text == prompt
                        && c.lines[1].text == answer
                }) =>
            {
                #[cfg(target_os = "macos")]
                if agent_browser {
                    assert!(app.browser.loaded(
                        &app.deck.active,
                        if second { "isolated" } else { "first" },
                        1
                    ));
                    app.browser.open = false;
                }
                if runtime && !second {
                    self.step = 130;
                    eprintln!("Native smoke step {}", self.step);
                    return;
                }
                if runtime {
                    let c = chat.unwrap();
                    if !app.deck.can_toggle_mutation() || c.usage.latest.is_none() {
                        return;
                    }
                    assert!(!c.mutation.enabled());
                    assert_eq!(c.usage.latest.as_ref().unwrap().tokens, 14709);
                    assert_eq!(c.usage.latest.as_ref().unwrap().limit, Some(32768));
                }
                if second {
                    app.change(Some(&self.first))
                } else if catalog {
                    self.click(app.model.center());
                    self.step = 80;
                    return;
                } else {
                    app.change(None)
                }
            }
            13 if app.deck.ready() && app.deck.active == self.first => {
                let a = app.deck.current().unwrap();
                assert_eq!(a.lines.len(), if runtime { 4 } else { 2 });
                if runtime {
                    assert!(a.mutation.enabled());
                    assert_eq!(a.usage.latest.as_ref().unwrap().tokens, 4354);
                }
                assert_eq!(a.lines[1].text, "The amber notebook is here.");
                assert_eq!(a.route["model"], "restart-amber");
                assert_eq!(
                    app.deck.chats[&self.second].lines[1].text,
                    "The indigo notebook is here."
                );
                if env::var_os("VARIANT1_NATIVE_TOOL_CATALOG").is_some() {
                    self.step = 200;
                    return;
                }
                if env::var_os("VARIANT1_NATIVE_TOOL_PROBE").is_some() {
                    self.click(app.composer.left_top() + vec2(65., 23.));
                    self.step = 23;
                    return;
                }
                if turns {
                    self.step = 150;
                    return;
                }
                if env::var_os("VARIANT1_NATIVE_MANAGE").is_some() {
                    self.step = 40;
                    return;
                }
                if env::var_os("VARIANT1_NATIVE_AUTOMATIONS").is_some() {
                    self.step = 90;
                    return;
                }
                self.snapshot(ctx, "conversation");
            }
            14 if self.output.join("conversation.png").exists() => {
                self.step = 20;
                #[cfg(target_os = "macos")]
                if agent_browser {
                    assert!(app.browser.loaded(&self.first, "shared", 2));
                    app.browser.open = false;
                    return;
                }
                #[cfg(target_os = "macos")]
                if let Ok(port) = env::var("VARIANT1_NATIVE_WEB_PROBE") {
                    let port = port.parse::<u16>().unwrap();
                    app.browser
                        .probe(self.first.clone(), format!("http://127.0.0.1:{port}/one"));
                    self.step = 14;
                }
            }
            #[cfg(target_os = "macos")]
            15 if app.browser.loaded(&self.first, "first", 1) => {
                let port = env::var("VARIANT1_NATIVE_WEB_PROBE")
                    .unwrap()
                    .parse::<u16>()
                    .unwrap();
                app.browser
                    .probe(self.first.clone(), format!("http://127.0.0.1:{port}/two"));
            }
            #[cfg(target_os = "macos")]
            16 if app.browser.loaded(&self.first, "shared", 2) => app.change(Some(&self.second)),
            #[cfg(target_os = "macos")]
            17 if app.deck.ready() && app.deck.active == self.second => {
                let port = env::var("VARIANT1_NATIVE_WEB_PROBE")
                    .unwrap()
                    .parse::<u16>()
                    .unwrap();
                app.browser.probe(
                    self.second.clone(),
                    format!("http://127.0.0.1:{port}/other"),
                );
            }
            #[cfg(target_os = "macos")]
            18 if app.browser.loaded(&self.second, "isolated", 1) => app.change(Some(&self.first)),
            #[cfg(target_os = "macos")]
            19 if app.deck.ready()
                && app.deck.active == self.first
                && app.browser.loaded(&self.first, "shared", 2) =>
            {
                app.browser.open = false;
            }
            #[cfg(target_os = "macos")]
            20 => {
                app.browser.open = true;
            }
            21 => {
                #[cfg(target_os = "macos")]
                if env::var_os("VARIANT1_NATIVE_WEB_PROBE").is_some()
                    && !app.browser.loaded(&self.first, "shared", 2)
                {
                    return;
                }
                fs::write(
                    self.output.join("owners.json"),
                    serde_json::to_vec(&[&self.first, &self.second]).unwrap(),
                )
                .unwrap();
                fs::write(self.output.join("ready"), b"two scoped chats").unwrap();
            }
            22 if self.output.join("close").exists() => {
                app.scripted_exit(ctx);
            }
            23 => self
                .input
                .push(Event::Text("Check the amber notebook again.".into())),
            24 if chat.is_some_and(|c| c.draft == "Check the amber notebook again.") => {
                self.click(app.send.center());
            }
            25 if chat.is_some_and(|c| c.pending.is_none() && c.lines.len() == 4) => {
                let c = app.deck.current().unwrap();
                assert_eq!(app.deck.active, self.first);
                assert_eq!(c.lines[3].text, "The amber notebook has two entries.");
                if env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("capabilities") {
                    let request = app.deck.inventory();
                    app.post(request);
                    self.step = 26;
                    return;
                }
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return;
            }
            26 if app.deck.workers.len() == 2 => {
                let workers = [
                    app.deck.workers[&self.first],
                    app.deck.workers[&self.second],
                ];
                fs::write(
                    self.output.join("workers.json"),
                    serde_json::to_vec(&workers).unwrap(),
                )
                .unwrap();
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return;
            }
            30 if app.deck.ready() => {
                if catalog {
                    if app.deck.catalog.is_empty() {
                        return;
                    }
                    assert_eq!(app.deck.default_model["model"], "restart-indigo");
                    assert_eq!(app.models.prefs.favorites.len(), 1);
                    assert!(
                        app.models
                            .prefs
                            .favorites
                            .iter()
                            .any(|key| key.model == "restart-amber"
                                && key.provider == "custom-restart-test")
                    );
                    let recent = app
                        .models
                        .prefs
                        .recent
                        .iter()
                        .map(|key| key.model.as_str())
                        .collect::<Vec<_>>();
                    assert_eq!(recent, ["restart-indigo", "restart-amber"]);
                }
                app.change(Some(&self.second));
            }
            31 if app.deck.ready() && app.deck.active == self.second => {
                let c = chat.unwrap();
                if turns {
                    if !c.goals.synced {
                        return;
                    }
                    assert!(c.goals.current.is_none());
                    assert!(c.controls.items.is_empty());
                }
                if runtime {
                    assert!(!c.mutation.enabled());
                }
                if let Ok(folder) = env::var("VARIANT1_NATIVE_MANAGE") {
                    let item = app
                        .deck
                        .sessions
                        .iter()
                        .find(|s| s.id == self.second)
                        .unwrap();
                    assert_eq!(item.title, "Violet notes");
                    assert_eq!(item.root, folder);
                    assert!(item.pinned && !item.archived);
                }
                assert_eq!(c.lines[1].text, "The indigo notebook is here.");
                assert_eq!(c.route["model"], "restart-indigo");
                if env::var_os("VARIANT1_NATIVE_AUTOMATIONS").is_some() {
                    self.step = 110;
                    return;
                }
                #[cfg(target_os = "macos")]
                if let Ok(port) = env::var("VARIANT1_NATIVE_WEB_PROBE") {
                    if !app.browser.open {
                        app.browser.open = true;
                        return;
                    }
                    assert!(
                        app.browser
                            .restored(&self.second, port.parse().unwrap(), &["other"])
                    );
                }
                app.change(Some(&self.first));
            }
            32 if app.deck.ready() && app.deck.active == self.first => {
                let c = chat.unwrap();
                assert_eq!(c.lines[1].text, "The amber notebook is here.");
                assert_eq!(c.route["model"], "restart-amber");
                if turns {
                    self.step = 191;
                    return;
                }
                if runtime {
                    self.step = 140;
                    return;
                }
                if env::var_os("VARIANT1_NATIVE_TOOL_PROBE").is_some() {
                    assert_eq!(c.lines[3].text, "The amber notebook has two entries.");
                    if env::var("VARIANT1_NATIVE_TOOL_PROBE").as_deref() == Ok("capabilities") {
                        let mut ids = vec![];
                        for line in [
                            &c.lines[1],
                            &app.deck.chats[&self.second].lines[1],
                            &c.lines[3],
                        ] {
                            assert_eq!(line.steps.len(), 1);
                            let step = line.steps[0].expect_tool();
                            assert_eq!(step.name, "Python");
                            assert_eq!(step.outcome, crate::deck::Outcome::Completed);
                            assert!(
                                step.duration.is_some() && step.preview.contains("native-notebook")
                            );
                            ids.push(&step.id);
                        }
                        fs::write(
                            self.output.join("steps.json"),
                            serde_json::to_vec(&ids).unwrap(),
                        )
                        .unwrap();
                        if env::var_os("VARIANT1_NATIVE_TOOL_CATALOG").is_some() {
                            self.step = 220;
                            return;
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                if let Ok(port) = env::var("VARIANT1_NATIVE_WEB_PROBE") {
                    if !app.browser.open {
                        app.browser.open = true;
                        return;
                    }
                    assert!(app.browser.restored(
                        &self.first,
                        port.parse().unwrap(),
                        if env::var_os("VARIANT1_NATIVE_NAVIGATION").is_some() {
                            &["result?word=ok&go=1", "two"]
                        } else {
                            &["one", "two"]
                        }
                    ));
                    self.click(app.browser.go_button.unwrap());
                }
            }
            33 => {
                #[cfg(target_os = "macos")]
                if env::var_os("VARIANT1_NATIVE_WEB_PROBE").is_some()
                    && !app.browser.loaded(&self.first, "isolated", 2)
                {
                    return;
                }
                fs::write(self.output.join("ready"), b"restored").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
}
