use super::*;
use crate::deck::recovery::{Phase, Status};

impl Smoke {
    pub(super) fn reply_recovery(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        self.fixture_root();
        let status = app.deck.recovery.status();
        let confirmation = env::var("VARIANT1_NATIVE_CONFIRMATION").as_deref() == Ok("1");
        match self.step {
            7 | 12
                if app.deck.ready()
                    && (status == Some(Status::Unconfirmed)
                        || self.step == 7
                            && confirmation
                            && status == Some(Status::Offered)
                            && app.deck.recovery.confirmation_only()) =>
            {
                assert!(app.deck.current().unwrap().pending.is_none());
                if self.step == 7 {
                    app.change(None);
                } else {
                    app.change(Some(&self.first));
                }
                self.step += 1;
                return true;
            }
            13 if app.deck.ready() && app.deck.active == self.first => {
                if status == Some(Status::Offered) {
                    self.snapshot(ctx, "conversation");
                    self.step = 14;
                }
                return true;
            }
            31 | 32 => {}
            _ => return false,
        }
        let transcript = self.step == 31;
        let (owner, phase, shot) = if transcript {
            (&self.second, Phase::Transcript, "add-reply")
        } else if confirmation {
            (&self.first, Phase::Confirmation, "save-reply")
        } else {
            (&self.first, Phase::Settlement, "save-reply")
        };
        if !app.deck.ready() || app.deck.active != *owner {
            return true;
        }
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none());
        let refresh = phase == Phase::Confirmation;
        let success = if refresh {
            "Completion status refreshed."
        } else {
            "Reply saved."
        };
        let hit = match self.answer_step {
            0 if status == Some(Status::Offered) => {
                assert_eq!(chat.lines.len(), if transcript { 1 } else { 2 });
                "Review reply"
            }
            1 if status == Some(Status::Review(phase)) => "Later",
            2 if status == Some(Status::Offered) => "Review reply",
            3 if status == Some(Status::Review(phase)) => {
                self.snapshot(ctx, shot);
                ""
            }
            4 if status == Some(Status::Review(phase))
                && self.output.join(format!("{shot}.png")).is_file() =>
            {
                if refresh {
                    "Refresh status"
                } else {
                    "Finish saving"
                }
            }
            5 if status.is_none() && chat.notice == success && chat.lines.len() == 2 => {
                assert!(chat.lines[0].user && !chat.lines[1].user);
                self.answer_step = 0;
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
        eprintln!("Native smoke step {} reply {}", self.step, self.answer_step);
        true
    }
}
