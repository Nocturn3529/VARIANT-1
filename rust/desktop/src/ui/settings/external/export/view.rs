use super::*;
use crate::ui::settings::external::view::code;

fn choose(ui: &mut Ui, choice: &mut Choice, editor: Uuid) -> Option<Decision> {
    ui.strong("Export saved view");
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    if choice.pick_folder(ui) {
        return None;
    }
    ui.label("File format");
    ui.horizontal_wrapped(|ui| {
        for option in [Format::Markdown, Format::JsonLines] {
            ui.selectable_value(&mut choice.format, option, option.name());
        }
    });
    ui.label("Full path to a new file");
    let hint = if cfg!(windows) {
        r"C:\Notes\view"
    } else {
        "/path/to/view"
    };
    let extension = if choice.format == Format::Markdown {
        "md"
    } else {
        "jsonl"
    };
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    if ui.small_button("Choose destination folder…").clicked() {
        choice.picker = Some(folder::Picker::new(ui));
        return None;
    }
    ui.add(
        TextEdit::multiline(&mut *choice.path)
            .id_salt(("context export", editor))
            .desired_width(f32::INFINITY)
            .desired_rows(2)
            .hint_text(format!("{hint}.{extension}")),
    );
    ui.weak("Choose an existing folder outside this profile. The filename and extension stay exactly as entered.");
    let valid = destination::valid(&choice.path);
    if !valid && !choice.path.is_empty() {
        ui.label(if cfg!(windows) {
            "Use a full local drive path with a filename. Remove repeated separators, hidden characters, dot segments and spaces around names."
        } else {
            "Use an absolute path with a filename. Remove repeated separators, hidden characters, dot segments and spaces around names."
        });
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Back").clicked() {
            Some(Decision::Back)
        } else if ui
            .add_enabled(valid, Button::new("Review export"))
            .clicked()
        {
            Some(Decision::Review)
        } else {
            None
        }
    })
    .inner
}

fn review(
    ui: &mut Ui,
    chat: &str,
    view: &Status,
    choice: &Choice,
    trial: bool,
) -> Option<Decision> {
    ui.strong(format!("Create a {} file?", choice.format.name()));
    ui.label("Chat");
    code(ui, chat);
    ui.label("Saved view");
    code(ui, &view.id);
    let [messages, cells, snapshots] = view.counts;
    ui.weak(format!(
        "{messages} messages   ·   {cells} cells   ·   {snapshots} snapshots"
    ));
    ui.label("New file");
    code(ui, &choice.path);
    ui.label("This exports the entire saved view, including entries outside the current filter. Retained text and snapshot details can contain private information.");
    ui.label("Referenced binary files are omitted. Existing files stay unchanged.");
    if trial {
        ui.strong("This writes a file outside the trial copy.");
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Back").clicked() {
            Some(Decision::Back)
        } else if ui.button("Create file").clicked() {
            Some(Decision::Confirm)
        } else {
            None
        }
    })
    .inner
}

fn outcome(ui: &mut Ui, choice: &Choice, result: &Outcome) -> Option<Decision> {
    match result {
        Outcome::Saved(saved) => {
            ui.strong(format!("{} file created", choice.format.name()));
            code(ui, &saved.path);
            ui.label(format!("{} text parts exported", token_count(saved.parts)));
            if saved.omitted > 0 {
                ui.strong(format!(
                    "{} unavailable text parts omitted",
                    token_count(saved.omitted)
                ));
            }
            ui.weak("Referenced binary files were omitted.");
            ui.label(format!(
                "Host report · {} bytes · SHA-256",
                token_count(saved.bytes)
            ));
            code(ui, &saved.hash);
        }
        Outcome::Exists | Outcome::Refused | Outcome::Unknown => {
            ui.label(match result {
                Outcome::Exists => "A file already exists there. It was left in place. Choose a new filename.",
                Outcome::Refused => "Export refused. Check the current chat, saved view and destination outside the profile.",
                _ => UNKNOWN,
            });
            code(ui, &choice.path);
        }
    }
    ui.button("Back to view")
        .clicked()
        .then_some(Decision::Done)
}

impl Panel {
    pub(in crate::ui::settings::external) fn draw_export(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        trial: bool,
        now: Instant,
    ) -> Option<Value> {
        let export = self.export.as_mut()?;
        let action = match &mut export.stage {
            Stage::Choose(choice) => choose(ui, choice, export.editor),
            Stage::Review(choice) => review(ui, &self.owner, &export.view, choice, trial),
            Stage::Pending { until, .. } => {
                if now >= *until {
                    self.finish_export(Outcome::Unknown);
                    ui.ctx().request_repaint();
                } else {
                    ui.weak("Waiting for the host to confirm file creation…");
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                None
            }
            Stage::Done(choice, result) => outcome(ui, choice, result),
        };
        self.decide(deck, action?, now)
    }
}
