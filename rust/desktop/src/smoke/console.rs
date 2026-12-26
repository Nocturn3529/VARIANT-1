use super::*;
use crate::console::{Kind, Mode};
use serde_json::{Value, json};

const AMBER: &str = "Amber • 東京";
const INDIGO: &str = "Indigo • café";
const PROCESS: &str = "Synthetic process Ω";

impl Smoke {
    pub(crate) fn terminal_command(&self, mut msg: Value) -> Value {
        self.fixture_root();
        assert_eq!(self.step, 13);
        assert!(msg.get("cwd").is_none() && msg.get("argv").is_none());
        assert!(msg["chat_id"] == self.first || msg["chat_id"] == self.second);
        msg["argv"] = json!(["/bin/cat"]);
        msg["force_pipe_fallback"] = (msg["chat_id"] == self.second).into();
        msg
    }

    pub(super) fn terminal(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let project = self.fixture_root().join("Console 東京");
        assert_eq!(project.canonicalize().unwrap(), project);
        if self.assign_project(app, project.clone()) {
            return true;
        }
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() {
            return true;
        }
        let c = &app.console;
        let first = app.deck.active == self.first;
        let second = app.deck.active == self.second;
        let ready = c.active(&app.deck) && c.ready() && !c.writing();
        assert!(c.note.is_empty(), "Synthetic terminal failed. {}", c.note);
        if ready {
            assert!(c.controls(), "The test host must enforce guarded controls");
        }
        let row = c.selected();
        let running = ready && row.is_some_and(|r| r.running());
        let text = &c.output.text;
        let session;
        let hit = match (self.step, self.answer_step) {
            (_, 0) if first => "Terminal",
            (13, 1) if ready && first => {
                assert!(c.rows.is_empty());
                "New terminal"
            }
            (13, 2 | 12) if running => {
                assert_eq!(c.rows.len(), 1);
                let r = row.unwrap();
                assert_eq!(r.mode, if first { Mode::Pty } else { Mode::Pipes });
                assert_eq!(PathBuf::from(&r.cwd), project);
                "Terminal input"
            }
            (13, 3 | 13) => {
                self.input
                    .push(Event::Text(if first { AMBER } else { INDIGO }.into()));
                ""
            }
            (13, 4) if c.line.as_str() == AMBER => "Send terminal line",
            (13, 14) if c.line.as_str() == INDIGO => {
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: eframe::egui::Key::Enter,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                }
                ""
            }
            (13, 5) if running && text.contains(AMBER) => "Find terminal output",
            (13, 6)
                if c.output.search.is_some()
                    && app.manager.targets.contains_key("Terminal search input") =>
            {
                self.input.push(Event::Text("東京".into()));
                ""
            }
            (13, 7) if running && c.output.search.as_ref().is_some_and(|s| !s.hits.is_empty()) => {
                assert!(c.line.is_empty() && !c.can_type() && !c.direct.pending());
                assert_eq!(c.output.search.as_ref().unwrap().query.as_str(), "東京");
                let pid = row.unwrap().pid.unwrap();
                assert!(pid > 1);
                fs::write(self.output.join("terminal-pid"), pid.to_string()).unwrap();
                self.snapshot(ctx, "terminal");
                ""
            }
            (13, 8) if self.output.join("terminal.png").exists() => "Close terminal search",
            (13, 9) if c.output.search.is_none() => {
                app.change(Some(&self.second));
                ""
            }
            (13, 10) if second => {
                assert!(!c.open && !ready);
                "Terminal"
            }
            (13, 11) if ready && second => {
                assert!(c.rows.is_empty() && text.is_empty() && c.line.is_empty());
                "New terminal"
            }
            (13, 15) if running && text.contains(INDIGO) => {
                assert_eq!(text.matches(INDIGO).count(), 1);
                assert!(!text.contains(AMBER));
                "Review terminal stop"
            }
            (13, 16) if c.confirming() => "Cancel terminal stop",
            (13, 17) if running && !c.confirming() => "Review terminal stop",
            (13, 18) if c.confirming() => "Confirm terminal stop",
            (13, 19) if ready && row.is_some_and(|r| !r.live()) => {
                assert!(second);
                assert_eq!(text.matches(INDIGO).count(), 1);
                app.post(Some(json!({"type":"process:start","chat_id":self.second,
                "command":["/usr/bin/printf","%s",PROCESS],"request_id":uuid::Uuid::new_v4().to_string()})));
                ""
            }
            (13, 20) => "Refresh terminals",
            (13, 21) if ready => {
                let Some(index) = c
                    .rows
                    .iter()
                    .position(|r| r.key.kind == Kind::Process && !r.live())
                else {
                    return true;
                };
                assert_eq!(c.rows.len(), 2);
                session = format!("Session {index}");
                &session
            }
            (13, 22) if ready && text.contains(PROCESS) => {
                assert_eq!(row.unwrap().mode, Mode::Process);
                assert_eq!(row.unwrap().code, Some(0));
                assert_eq!(text, PROCESS);
                self.snapshot(ctx, "process");
                ""
            }
            (13, 23) if self.output.join("process.png").exists() => "Split terminal",
            (13, 24) if c.picking_split => {
                let index = c
                    .rows
                    .iter()
                    .position(|r| r.key.kind == Kind::Terminal)
                    .unwrap();
                session = format!("Watch session {index}");
                &session
            }
            (13, 25)
                if c.watch
                    .as_ref()
                    .is_some_and(|w| w.output.text.contains(INDIGO)) =>
            {
                assert_eq!(text, PROCESS);
                assert!(c.watched().is_some_and(|r| r.mode == Mode::Pipes));
                self.snapshot(ctx, "terminal-split");
                ""
            }
            (13, 26) if self.output.join("terminal-split.png").exists() => "Switch terminal split",
            (13, 27) if text.contains(INDIGO) => {
                assert!(c.watch.as_ref().is_some_and(|w| w.output.text == PROCESS));
                "Close terminal split"
            }
            (13, 28) if c.watch.is_none() => {
                assert_eq!(c.rows.len(), 2);
                app.change(Some(&self.first));
                ""
            }
            (13, 29) | (32, 1) if first && ready && text.contains(AMBER) => {
                assert_eq!(c.rows.len(), 1);
                assert!(!text.contains(INDIGO) && !text.contains(PROCESS));
                assert_eq!(row.unwrap().live(), self.step == 13);
                "Hide terminal"
            }
            (13, 30) | (32, 2) if !c.open => return false,
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} terminal {}",
            self.step, self.answer_step
        );
        true
    }
}
