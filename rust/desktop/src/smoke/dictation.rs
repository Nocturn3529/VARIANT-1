use super::*;
use crate::voice::dictation::Phase;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

impl Smoke {
    pub(crate) fn recording_provider(&self, msg: &mut Value) {
        if env::var("VARIANT1_NATIVE_DICTATION").as_deref() != Ok("1")
            || msg["type"] != "speech:settings"
        {
            return;
        }
        self.fixture_root();
        assert_eq!(msg["ok"], true);
        assert_eq!(msg["session_id"], self.first);
        msg["voice"]["stt"] = json!({"provider":"local","available":true,"providers":[
            {"id":"local","name":"Offline test","available":true,"configured":true,
             "kind":"local","destination":"local","voice":"","voices":[]}
        ]});
    }

    pub(crate) fn transcription(&mut self, msg: &Value) -> Value {
        self.fixture_root();
        assert_eq!(env::var("VARIANT1_NATIVE_DICTATION").as_deref(), Ok("1"));
        assert_eq!(self.step, 13);
        assert_eq!(self.answer_step, 10);
        assert!(!self.transcription_sent);
        assert_eq!(msg["type"], "voice:transcribe");
        assert_eq!(msg["session_id"], self.first);
        assert_eq!(msg["approved"], true);
        assert_eq!(msg["expected_revision"].as_str().unwrap().len(), 64);
        assert_eq!(msg.as_object().unwrap().len(), 6);
        let wav = STANDARD.decode(msg["audio"].as_str().unwrap()).unwrap();
        assert_eq!(wav.len(), 32044);
        assert_eq!(&wav[..4], b"RIFF");
        assert!(wav[44..].iter().all(|b| *b == 0));
        self.transcription_sent = true;
        json!({"type":"transcript","session_id":self.first,"request_id":msg["request_id"],"text":"Voice note 東京"})
    }

    pub(super) fn dictation(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let root = self.fixture_root();
        let state = app.dictation.as_ref().map(|d| &d.phase);
        assert!(!matches!(state, Some(Phase::Failed(_))));
        let chat = app.deck.chats.get_mut(&self.first).unwrap();
        assert!(chat.pending.is_none());
        if self.step == 32 {
            assert!(state.is_none() && !self.transcription_sent && chat.draft.is_empty());
            return false;
        }
        let hit = match self.answer_step {
            0 => {
                chat.draft = "My".into();
                "Dictate"
            }
            1 | 6 if matches!(state, Some(Phase::Ready)) => "Record",
            2 | 7 if matches!(state, Some(Phase::Recording(_))) => "Stop recording",
            3 if matches!(state, Some(Phase::Review(_))) => {
                self.snapshot(ctx, "dictation-review");
                ""
            }
            4 if root.join("dictation-review.png").is_file() => "Cancel dictation",
            5 if state.is_none() => {
                assert!(!self.transcription_sent && chat.draft == "My");
                "Dictate"
            }
            8 if matches!(state, Some(Phase::Review(_))) => "",
            9 => "Transcribe",
            10 if matches!(state, Some(Phase::Transcript(_))) => {
                assert!(self.transcription_sent && chat.draft == "My");
                self.snapshot(ctx, "dictation-transcript");
                ""
            }
            11 if root.join("dictation-transcript.png").is_file() => "Add to draft",
            12 if state.is_none() => {
                assert_eq!(chat.draft, "My Voice note 東京");
                chat.draft.clear();
                return false;
            }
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
            "Native smoke step {} dictation {}",
            self.step, self.answer_step
        );
        true
    }
}
