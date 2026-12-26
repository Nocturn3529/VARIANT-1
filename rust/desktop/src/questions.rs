use crate::{art::*, widgets::sub};
use eframe::egui::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize, PartialEq, Eq)]
struct OptionLabel {
    label: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Question {
    id: String,
    question: String,
    header: String,
    #[serde(rename = "multiSelect", default)]
    multi: bool,
    options: Vec<OptionLabel>,
}

#[derive(Default)]
struct Answer {
    selected: Vec<String>,
    custom: String,
}

impl Answer {
    fn toggle(&mut self, q: &Question, label: &str) {
        if q.multi {
            if let Some(index) = self.selected.iter().position(|v| v == label) {
                self.selected.remove(index);
            } else {
                self.selected.push(label.to_owned());
            }
        } else {
            self.custom.clear();
            self.selected = vec![label.to_owned()];
        }
    }

    fn value(&self, multi: bool) -> Option<Value> {
        let mut output = self.selected.clone();
        let custom = self.custom.trim();
        if !custom.is_empty() && !output.iter().any(|s| s.eq_ignore_ascii_case(custom)) {
            output.push(custom.into());
        }
        if output.is_empty() {
            None
        } else if multi {
            Some(json!(output))
        } else {
            Some(json!(output[0]))
        }
    }
}

struct Request {
    key: String,
    started: Instant,
}
impl Request {
    fn new() -> Self {
        Self {
            key: Uuid::new_v4().to_string(),
            started: Instant::now(),
        }
    }
    fn matches(&self, msg: &Value) -> bool {
        msg["request_id"] == self.key
    }
    fn expired(&self) -> bool {
        self.started.elapsed() > Duration::from_secs(15)
    }
}

struct Form {
    id: String,
    run: String,
    questions: Vec<Question>,
    index: usize,
    draft: Vec<Answer>,
    submission: Option<Request>,
    error: String,
}

fn owner(msg: &Value) -> Option<&str> {
    let chat = msg["chat_id"].as_str().filter(|id| !id.is_empty());
    let session = msg["session_id"].as_str().filter(|id| !id.is_empty());
    if chat.is_some() && session.is_some() && chat != session {
        None
    } else {
        chat.or(session)
    }
}

impl Form {
    fn parse(chat: &str, msg: &Value) -> Option<Self> {
        if owner(msg) != Some(chat) || (msg["kind"].is_string() && msg["kind"] != "clarification") {
            return None;
        }
        let id = msg["id"].as_str()?.to_owned();
        let run = msg["run_id"].as_str()?.to_owned();
        let questions = serde_json::from_value::<Vec<Question>>(msg["questions"].clone()).ok()?;
        let mut ids = HashSet::new();
        if id.is_empty()
            || run.is_empty()
            || questions.is_empty()
            || questions.iter().any(|q| {
                q.id.is_empty()
                    || !ids.insert(&q.id)
                    || q.question.trim().is_empty()
                    || q.options.iter().any(|o| o.label.trim().is_empty())
            })
        {
            return None;
        }
        let draft = questions.iter().map(|_| Answer::default()).collect();
        Some(Self {
            id,
            run,
            questions,
            draft,
            index: 0,
            submission: None,
            error: String::new(),
        })
    }

    fn preserve(&mut self, previous: &mut Self) {
        if self.questions == previous.questions && self.run == previous.run {
            std::mem::swap(self, previous);
        } else {
            self.error = "The questions changed. Review them before answering.".into();
        }
    }

    fn send(&mut self, chat: &str, skip: bool) -> Option<Value> {
        if self.submission.is_some() {
            return None;
        }
        let mut answers = json!({});
        if !skip {
            for (idx, (q, draft)) in self.questions.iter().zip(&self.draft).enumerate() {
                let Some(answer) = draft.value(q.multi) else {
                    self.index = idx;
                    self.error = "Choose an option or type an answer.".into();
                    return None;
                };
                answers[&q.id] = answer;
            }
        }
        let request = Request::new();
        let msg = json!({"type":"clarification:response","chat_id":chat,"request_id":request.key,
            "id":self.id,"answers":answers,"skipped":skip});
        self.submission = Some(request);
        self.error.clear();
        Some(msg)
    }
}

#[derive(Default)]
struct Inbox {
    forms: Vec<Form>,
    listing: Option<Request>,
    stale: bool,
    warning: String,
}

impl Inbox {
    fn refresh(&mut self, chat: &str) -> Option<Value> {
        if self.listing.is_some() || chat.is_empty() {
            return None;
        }
        let request = Request::new();
        let cmd = json!({"type":"clarification:list","chat_id":chat,"request_id":request.key});
        self.listing = Some(request);
        self.warning.clear();
        Some(cmd)
    }
    fn ingest(&mut self, chat: &str, msg: &Value) -> Option<Value> {
        match msg["type"].as_str()? {
            "clarification:snapshot" if self.listing.as_ref().is_some_and(|r| r.matches(msg)) => {
                self.listing = None;
                let Some(items) = msg["pending"].as_array() else {
                    self.warning = "Could not refresh questions.".into();
                    self.stale = true;
                    return None;
                };
                let mut forms = Vec::new();
                for row in items {
                    let Some(mut form) = Form::parse(chat, row) else {
                        continue;
                    };
                    if forms.iter().any(|f: &Form| f.id == form.id) {
                        continue;
                    }
                    if let Some(old) = self.forms.iter_mut().find(|f| f.id == form.id) {
                        form.preserve(old);
                    }
                    forms.push(form);
                }
                self.forms = forms;
                self.stale = false;
                self.warning.clear();
            }
            "clarification:request" => {
                let mut form = Form::parse(chat, msg)?;
                self.listing = None;
                if let Some(old) = self.forms.iter_mut().find(|f| f.id == form.id) {
                    form.preserve(old);
                    *old = form;
                } else {
                    self.forms.push(form);
                }
                self.warning.clear();
                if self.stale {
                    return self.refresh(chat);
                }
            }
            "clarification:closed" | "clarification:response:ack" => {
                let index = self.forms.iter().position(|f| msg["id"] == f.id)?;
                let form = &mut self.forms[index];
                if msg["run_id"].as_str().is_some_and(|id| id != form.run) {
                    return None;
                }
                let correlated = msg["type"] == "clarification:response:ack"
                    || msg["request_id"]
                        .as_str()
                        .is_some_and(|key| !key.is_empty());
                if correlated && !form.submission.as_ref().is_some_and(|r| r.matches(msg)) {
                    return None;
                }
                self.listing = None;
                if matches!(
                    msg["status"].as_str(),
                    Some("resolved" | "answered" | "skipped" | "cancelled" | "timed_out")
                ) {
                    self.forms.remove(index);
                } else {
                    form.submission = None;
                    form.error = "Answer wasn’t accepted. Check the current question.".into();
                    self.stale = true;
                    return self.refresh(chat);
                }
            }
            _ => {}
        }
        None
    }
}

#[derive(Default)]
pub struct Questions {
    by_chat: HashMap<String, Inbox>,
    #[cfg(feature = "smoke")]
    pub buttons: Vec<(String, Pos2)>,
}

impl Questions {
    pub fn list_unavailable(&mut self, msg: &Value) -> bool {
        if msg["error"] != "unsupported_operation" {
            return false;
        }
        let Some(inbox) = self
            .by_chat
            .values_mut()
            .find(|inbox| inbox.listing.as_ref().is_some_and(|r| r.matches(msg)))
        else {
            return false;
        };
        inbox.listing = None;
        if !inbox.forms.is_empty() {
            inbox.warning = "This host cannot refresh questions.".into();
        }
        true
    }

    pub fn refresh(&mut self, chat: &str) -> Option<Value> {
        self.by_chat.entry(chat.into()).or_default().refresh(chat)
    }
    pub fn pending(&self, chat: &str) -> bool {
        self.by_chat.get(chat).is_some_and(|i| !i.forms.is_empty())
    }
    pub fn pending_chats(&self) -> usize {
        self.by_chat
            .values()
            .filter(|i| !i.forms.is_empty())
            .count()
    }
    pub(crate) fn forget(&mut self, chat: &str) {
        self.by_chat.remove(chat);
    }
    pub fn waiting(&self) -> bool {
        self.by_chat
            .values()
            .any(|i| i.listing.is_some() || i.forms.iter().any(|f| f.submission.is_some()))
    }
    pub fn ingest(&mut self, msg: &Value) -> Option<Value> {
        let chat = owner(msg)?;
        self.by_chat
            .entry(chat.into())
            .or_default()
            .ingest(chat, msg)
    }
    pub fn failed(&mut self, cmd: &Value) {
        let Some(inbox) = owner(cmd).and_then(|chat| self.by_chat.get_mut(chat)) else {
            return;
        };
        if inbox.listing.as_ref().is_some_and(|r| r.matches(cmd)) {
            inbox.listing = None;
            inbox.warning = "Could not fetch questions.".into();
        }
        for form in &mut inbox.forms {
            if form.submission.as_ref().is_some_and(|r| r.matches(cmd)) {
                form.submission = None;
                form.error = "Answer was not sent. Your draft is here.".into();
            }
        }
    }
    pub fn offline(&mut self) {
        for inbox in self.by_chat.values_mut() {
            inbox.listing = None;
            inbox.stale = true;
            for form in &mut inbox.forms {
                if form.submission.take().is_some() {
                    form.error = "Your answer wasn’t confirmed. Review it before retrying.".into();
                }
            }
        }
    }
    pub fn expire(&mut self) -> Option<Value> {
        for (chat, inbox) in &mut self.by_chat {
            if inbox.listing.as_ref().is_some_and(Request::expired) {
                inbox.listing = None;
                inbox.warning = "Could not refresh questions.".into();
            }
            for form in &mut inbox.forms {
                if form.submission.as_ref().is_some_and(Request::expired) {
                    form.submission = None;
                    form.error =
                        "The host didn’t confirm the answer. Review it before retrying.".into();
                    inbox.stale = true;
                    inbox.listing = None;
                    return inbox.refresh(chat);
                }
            }
        }
        None
    }
}

impl Questions {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        owner: &str,
        area: Rect,
        enabled: bool,
    ) -> (f32, Option<Value>) {
        #[cfg(feature = "smoke")]
        self.buttons.clear();
        let Some(inbox) = self.by_chat.get_mut(owner) else {
            return (area.bottom(), None);
        };
        if inbox.forms.is_empty() && inbox.warning.is_empty() {
            return (area.bottom(), None);
        }
        let height = if inbox.forms.is_empty() {
            38.
        } else {
            area.height().min(244.)
        };
        let bounds = Rect::from_min_size(
            area.left_bottom() - vec2(0., height),
            vec2(area.width(), height),
        );
        ui.painter()
            .rect(bounds, 0., PANEL, (1., EDGE), StrokeKind::Inside);
        let mut cmd = None;
        let top = bounds.top() - 6.;
        let Some(form) = inbox.forms.first_mut() else {
            let mut item = sub(ui, bounds.shrink(6.), ("ask-retry", owner));
            item.horizontal(|ui| {
                ui.weak(&inbox.warning);
                if ui.add_enabled(enabled, Button::new("Retry")).clicked() {
                    cmd = inbox.refresh(owner);
                }
            });
            return (top, cmd);
        };
        let allowed = enabled && !inbox.stale && form.submission.is_none();
        let count = form.questions.len();
        let idx = form.index;
        let question = &form.questions[idx];
        let draft = &mut form.draft[idx];
        let body = bounds.shrink2(vec2(12., 10.));
        let key = ("ask", owner, &form.id, idx);
        let mut content = sub(
            ui,
            Rect::from_min_max(body.min, body.max - vec2(0., 36.)),
            key,
        );
        ScrollArea::vertical()
            .id_salt(key)
            .show(&mut content, |ui| {
                let caption = if count > 1 {
                    format!("{} · {} of {count}", question.header, idx + 1)
                } else {
                    question.header.clone()
                };
                ui.label(RichText::new(caption).size(11.5).color(GREEN));
                ui.strong(&question.question);
                ui.add_enabled_ui(allowed, |ui| {
                    for option in &question.options {
                        let selected = draft.selected.contains(&option.label);
                        let response = if question.multi {
                            let mut on = selected;
                            ui.checkbox(&mut on, &option.label)
                        } else {
                            ui.radio(selected, &option.label)
                        };
                        #[cfg(feature = "smoke")]
                        self.buttons
                            .push((option.label.clone(), response.rect.center()));
                        if response.clicked() {
                            draft.toggle(question, &option.label);
                            form.error.clear();
                        }
                        if !option.description.is_empty() {
                            ui.label(RichText::new(&option.description).color(MUTED).size(12.));
                        }
                    }
                    let field = ui.add(
                        TextEdit::singleline(&mut draft.custom)
                            .char_limit(500)
                            .hint_text("Or write your own answer")
                            .desired_width(f32::INFINITY),
                    );
                    if field.changed() {
                        if !question.multi && !draft.custom.trim().is_empty() {
                            draft.selected.clear();
                        }
                        form.error.clear();
                    }
                });
                for warning in [&inbox.warning, &form.error] {
                    if !warning.is_empty() {
                        ui.colored_label(Color32::LIGHT_RED, warning);
                    }
                }
            });
        let mut footer = sub(
            ui,
            Rect::from_min_max(body.left_bottom() - vec2(0., 26.), body.max),
            ("question-actions", owner),
        );
        let mut send = None;
        let mut retry = false;
        footer.horizontal_centered(|ui| {
            if !inbox.warning.is_empty() {
                retry = ui.add_enabled(enabled, Button::new("Refresh")).clicked();
            } else if count > 1
                && ui
                    .add_enabled(allowed && idx > 0, Button::new("Back"))
                    .clicked()
            {
                form.index = idx.saturating_sub(1);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let last = idx + 1 == count;
                let label = if form.submission.is_some() {
                    "Sending…"
                } else if last {
                    "Submit"
                } else {
                    "Next"
                };
                let response = ui.add_enabled(
                    allowed && draft.value(question.multi).is_some(),
                    Button::new(RichText::new(label).color(INK)).fill(PAPER),
                );
                #[cfg(feature = "smoke")]
                self.buttons.push((label.into(), response.rect.center()));
                if response.clicked() {
                    if last {
                        send = Some(false);
                    } else {
                        form.index += 1;
                    }
                }
                let skip = ui.add_enabled(allowed, Button::new("Skip").frame(false));
                #[cfg(feature = "smoke")]
                self.buttons.push(("Skip".into(), skip.rect.center()));
                if skip.clicked() {
                    send = Some(true);
                }
            });
        });
        if let Some(skip) = send {
            cmd = form.send(owner, skip);
        }
        if retry {
            cmd = inbox.refresh(owner);
        }
        (top, cmd)
    }
}

#[cfg(test)]
#[path = "question_tests.rs"]
mod tests;
