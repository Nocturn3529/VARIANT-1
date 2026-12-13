use crate::ui::Desktop;
use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, ViewportCommand, vec2};
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Smoke {
    pub input: Vec<Event>,
    output: PathBuf,
    step: u8,
    first: String,
    second: String,
    target: Option<Pos2>,
    answer_step: usize,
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
        let restore = env::var("VARIANT1_NATIVE_RESTORE").as_deref() == Ok("1");
        let [first, second] = if restore {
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
    fn snapshot(&self, ctx: &Context, name: &str) {
        let path = self.output.join(format!("{name}.png"));
        ctx.request_screenshot(move |pixels| {
            image::save_buffer(
                path,
                pixels.as_raw(),
                pixels.width() as u32,
                pixels.height() as u32,
                image::ColorType::Rgba8,
            )
            .expect("capture disposable native window");
        });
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
            0 if app.deck.ready() && app.deck.catalog.iter().any(|m| m.model == model) => {
                self.first = app.deck.active.clone();
                self.snapshot(ctx, "welcome");
            }
            1 if self.output.join("welcome.png").is_file() => self.click(app.model.center()),
            2 if app.menu => self.snapshot(ctx, "models"),
            3 | 8
                if app.deck.ready()
                    && app.deck.catalog.iter().any(|m| m.model == model)
                    && self.output.join("models.png").is_file() =>
            {
                if second {
                    assert_ne!(app.deck.active, self.first);
                    self.second = app.deck.active.clone();
                }
                if !app.menu {
                    self.click(app.model.center());
                    return;
                }
                if app.filter.is_empty() {
                    self.input.push(Event::Text(model.to_owned()));
                    return;
                }
                assert_eq!(app.filter, model);
                let Some((_, rect)) = app.model_rows.iter().find(|(idx, _)| {
                    let choice = &app.deck.catalog[*idx];
                    choice.model == model && choice.provider == "custom-restart-test"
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
                if second {
                    app.change(Some(&self.first))
                } else {
                    app.change(None)
                }
            }
            13 if app.deck.ready() && app.deck.active == self.first => {
                let a = app.deck.current().unwrap();
                assert_eq!(a.lines.len(), 2);
                assert_eq!(a.lines[1].text, "The amber notebook is here.");
                assert_eq!(a.route["model"], "restart-amber");
                assert_eq!(
                    app.deck.chats[&self.second].lines[1].text,
                    "The indigo notebook is here."
                );
                if env::var_os("VARIANT1_NATIVE_TOOL_PROBE").is_some() {
                    self.click(app.composer.left_top() + vec2(65., 23.));
                    self.step = 23;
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
                ctx.send_viewport_cmd(ViewportCommand::Close)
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
                #[cfg(target_os = "macos")]
                {
                    app.browser.open = env::var_os("VARIANT1_NATIVE_WEB_PROBE").is_some();
                }
                app.change(Some(&self.second));
            }
            31 if app.deck.ready() && app.deck.active == self.second => {
                let c = chat.unwrap();
                assert_eq!(c.lines[1].text, "The indigo notebook is here.");
                assert_eq!(c.route["model"], "restart-indigo");
                #[cfg(target_os = "macos")]
                if let Ok(port) = env::var("VARIANT1_NATIVE_WEB_PROBE") {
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
                            let step = &line.steps[0];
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
                    }
                }
                #[cfg(target_os = "macos")]
                if let Ok(port) = env::var("VARIANT1_NATIVE_WEB_PROBE") {
                    assert!(app.browser.restored(
                        &self.first,
                        port.parse().unwrap(),
                        &["one", "two"]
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
