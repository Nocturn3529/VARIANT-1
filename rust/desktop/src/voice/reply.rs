use super::{
    Deck, Duration, Instant, REVIEW_WINDOW, Settings, TIMEOUT, Uuid, Value, Zeroizing, json, sample,
};
use crate::speech::{Sound, decode_reply};

pub(crate) const UNAVAILABLE: &str =
    "No matching voice review. Check Voice in Settings and reopen the saved reply.";
const UNCONFIRMED: &str =
    "Playback was not confirmed. The voice provider may already have received this reply.";
const PLAY_TIMEOUT: Duration = Duration::from_secs(70);
const TOO_LARGE: &str =
    "The audio was too large to play. The service may still charge for this request.";

pub(crate) fn saved_node(row: &Value) -> Option<String> {
    let id = row["node_id"].as_str()?;
    let text = row["text"].as_str()?;
    (row["role"] == "assistant"
        && row.get("content_omitted").is_none()
        && !id.is_empty()
        && id.trim() == id
        && id.chars().count() <= 256
        && !id.chars().any(char::is_control)
        && !text.trim().is_empty()
        && text.chars().take(12001).count() <= 12000)
        .then(|| id.to_owned())
}

pub(crate) enum Step {
    Loading,
    Review,
    Waiting,
    Ready(Zeroizing<Vec<u8>>),
    Playing(Sound),
    Notice(&'static str),
}

pub(crate) struct Panel {
    chat: String,
    epoch: u64,
    page: Option<u64>,
    index: usize,
    node: String,
    text: Zeroizing<String>,
    digest: String,
    request: String,
    revision: Zeroizing<String>,
    choice: Value,
    started: Instant,
    deadline: Instant,
    pub(crate) step: Step,
}

fn reviewed_voice(msg: &Value) -> Option<(&str, Value)> {
    if msg["type"] != "speech:reply:reviewed"
        || msg["status"] != "review"
        || msg["ok"] != true
        || msg.as_object()?.len() != 9
    {
        return None;
    }
    let revision = msg["revision"].as_str()?;
    if revision.len() != 64
        || !revision
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let settings = Settings::parse(&msg["voice"])?;
    let mut choice = sample::offer(&settings, &msg["voice"]["sample"])?;
    let fields = choice.as_object_mut()?;
    fields.remove("schema");
    fields.remove("text");
    Some((revision, choice))
}

impl Panel {
    pub(crate) fn begin(deck: &Deck, index: usize, now: Instant) -> Option<(Box<Self>, Value)> {
        let (lines, page) = deck.speech_lines()?;
        let line = lines.get(index)?;
        let node = line.speech_node.as_ref()?;
        if line.user
            || line.omitted
            || lines
                .iter()
                .filter(|l| l.speech_node.as_ref() == Some(node))
                .count()
                != 1
        {
            return None;
        }
        let panel = Box::new(Self {
            chat: deck.active.clone(),
            epoch: deck.epoch,
            page,
            index,
            node: node.clone(),
            text: Zeroizing::new(line.text.clone()),
            digest: crate::review::sha256(line.text.as_bytes()),
            request: Uuid::new_v4().to_string(),
            revision: Zeroizing::default(),
            choice: Value::Null,
            started: now,
            deadline: now + TIMEOUT,
            step: Step::Loading,
        });
        let read = panel.command("speech:reply:review");
        Some((panel, read))
    }

    fn command(&self, kind: &str) -> Value {
        let mut msg = json!({"type":kind,"session_id":self.chat,"request_id":self.request,
            "node_id":self.node,"text_sha256":self.digest});
        if kind != "speech:reply:review" {
            msg["expected_revision"] = self.revision.as_str().into();
        }
        msg
    }

    pub(crate) fn bound(&self, deck: &Deck) -> bool {
        deck.epoch == self.epoch
            && deck.active == self.chat
            && deck.speech_lines().is_some_and(|(lines, page)| {
                page == self.page
                    && lines.get(self.index).is_some_and(|line| {
                        !line.user
                            && !line.omitted
                            && line.speech_node.as_ref() == Some(&self.node)
                            && line.text == self.text.as_str()
                    })
            })
    }

    pub(crate) fn review(&self) -> Option<(&str, &Value)> {
        matches!(self.step, Step::Review).then(|| (self.text.trim(), &self.choice))
    }

    pub(crate) fn approve(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !matches!(self.step, Step::Review) || !self.bound(deck) || now >= self.deadline {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        if id == self.request {
            return None;
        }
        self.request = id;
        let mut msg = self.command("speech:reply");
        msg["choice"] = self.choice.take();
        msg["approved"] = true.into();
        self.step = Step::Waiting;
        self.deadline = now + PLAY_TIMEOUT;
        Some(msg)
    }

    pub(crate) fn cancel(&self, deck: &Deck) -> Option<Value> {
        (deck.epoch == self.epoch && deck.active == self.chat && matches!(self.step, Step::Waiting))
            .then(|| self.command("speech:reply:cancel"))
    }

    fn notice(&mut self, notice: &'static str) {
        self.revision = Zeroizing::default();
        self.choice = Value::Null;
        self.step = Step::Notice(notice);
    }

    pub(crate) fn failed(&mut self) {
        self.notice("Couldn’t send the playback request. Reopen the reply to try again.");
    }

    pub(crate) fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) {
        if !matches!(self.step, Step::Loading | Step::Waiting)
            || !self.bound(deck)
            || msg["request_id"] != self.request
            || now >= self.deadline
        {
            return;
        }
        let matches = msg["session_id"] == self.chat
            && msg["text_sha256"] == self.digest
            && msg["node_id"] == self.node;
        if matches!(self.step, Step::Loading) {
            if matches && let Some((revision, choice)) = reviewed_voice(msg) {
                self.revision = Zeroizing::new(revision.to_owned());
                self.choice = choice;
                self.deadline = self.started + REVIEW_WINDOW;
                self.step = Step::Review;
            } else {
                self.notice(UNAVAILABLE);
            }
        } else if matches
            && msg["type"] == "speech:reply:result"
            && msg["expected_revision"] == self.revision.as_str()
            && msg["status"] == "too_large"
            && msg["ok"] == false
            && msg.as_object().is_some_and(|v| v.len() == 8)
        {
            self.notice(TOO_LARGE);
        } else if matches
            && msg["type"] == "speech:reply:result"
            && msg["expected_revision"] == self.revision.as_str()
            && msg["status"] == "ready"
            && msg["ok"] == true
            && msg.as_object().is_some_and(|v| v.len() == 10)
            && let Some(bytes) = decode_reply(msg)
        {
            self.step = Step::Ready(Zeroizing::new(bytes));
            self.revision = Zeroizing::default();
        } else {
            self.notice(UNCONFIRMED);
        }
    }

    pub(crate) fn tick(&mut self, deck: &Deck, now: Instant) -> bool {
        if !self.bound(deck) {
            return false;
        }
        match &mut self.step {
            Step::Playing(sound) => return sound.is_playing(),
            Step::Notice(_) => {}
            Step::Loading | Step::Review if now >= self.deadline => {
                self.notice("Voice review expired. Reopen this reply to review it again.")
            }
            _ if now >= self.deadline => self.notice(UNCONFIRMED),
            Step::Ready(audio) => {
                self.step = match Sound::start(std::mem::take(&mut **audio)) {
                    Some(sound) => Step::Playing(sound),
                    None => Step::Notice("Audio arrived but couldn’t play on this Mac."),
                }
            }
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::fixture;
