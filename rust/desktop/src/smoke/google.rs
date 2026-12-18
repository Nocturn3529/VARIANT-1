use super::*;
use crate::accounts::{
    Provider, Stage,
    google::{
        ID,
        fixture::{CLIENT, config, pending},
    },
};
use serde_json::{Value, json};

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_GOOGLE_ACCOUNT").as_deref() == Ok("1")
}

pub(super) fn reply(cmd: &Value, step: u8, active: &mut Option<String>) -> Option<Value> {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step > 0 {
        assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    }
    match step {
        0 | 1 | 4 | 7 | 9 | 11 => {
            assert!(cmd == &json!({"type":"config:get","request_id":id}));
            assert!(active.is_none());
            if step == 0 {
                return None;
            }
            Some(config(
                id,
                matches!(step, 7 | 9),
                match step {
                    7 | 9 => 8,
                    11 => 9,
                    _ => 7,
                },
            ))
        }
        2 | 5 => {
            assert!(
                cmd == &json!({"type":"cloud:oauth:start","provider":ID,"request_id":id,"expected_revision":7,"expected_client_id":CLIENT,"open_browser":false,"allow_free_enrollment":step==5})
            );
            assert!(active.replace(id.to_owned()).is_none());
            Some(pending(id))
        }
        3 | 6 => {
            assert!(cmd == &json!({"type":"cloud:oauth:cancel","provider":ID,"request_id":id}));
            assert!(active.take().as_deref() == Some(id));
            Some(
                json!({"type":"cloud:oauth:cancelled","provider":ID,"request_id":id,"cancelled":true,"may_have_applied":step==6}),
            )
        }
        8 => {
            assert!(
                cmd == &json!({"type":"cloud:provider:check","provider":ID,"request_id":id,"expected_revision":8,"expected_client_id":CLIENT})
            );
            Some(
                json!({"type":"cloud:provider:checked","provider":ID,"request_id":id,"connection":{"state":"ready","checked_at":1.0}}),
            )
        }
        10 => {
            assert!(
                cmd == &json!({"type":"cloud:oauth:disconnect","provider":ID,"request_id":id,"expected_revision":8,"expected_client_id":CLIENT})
            );
            Some(json!({"type":"cloud:oauth:disconnected","provider":ID,"request_id":id}))
        }
        _ => panic!("Unexpected Google action"),
    }
}

impl Smoke {
    pub(super) fn google_account(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel.filter(|a| matches!(a.stage, Stage::Ready));
        let google = ready.and_then(|a| a.status(Provider::Google));
        let choice = panel.and_then(|a| match &a.stage {
            Stage::Review(r) if r.provider == Provider::Google => Some(r.allow_free_enrollment),
            _ => None,
        });
        let link=panel.is_some_and(|a|matches!(&a.stage,Stage::Waiting{verification:Some(v),..} if v.code.is_none() && v.address.starts_with("https://accounts.google.com/")));
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if ready.is_some() => {
                assert!(
                    google.is_some_and(|s| s.google_client.as_deref() == Some(CLIENT)
                        && s.available
                        && !s.stored
                        && !s.connected),
                    "Expected passive Google metadata"
                );
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Refresh accounts"
                }
            }
            3 if self.step == 32 && !app.settings.open => return false,
            _ if self.step == 32 => return true,
            3 | 7 if google.is_some_and(|s| !s.stored) => "Google AI (Antigravity)",
            4 if choice == Some(false) => {
                self.snapshot(ctx, "google-review");
                ""
            }
            5 if self.output.join("google-review.png").is_file() => "Confirm account change",
            6 | 10 if link => "Cancel sign-in",
            8 if choice == Some(false) => "Google free enrollment",
            9 if choice == Some(true) => "Confirm account change",
            11 if google.is_some_and(|s| s.connected) => {
                assert!(
                    ready
                        .and_then(|r| r.notice)
                        .is_some_and(|s| s.contains("may already have happened"))
                );
                "Check Google AI…"
            }
            12 if choice == Some(false) => "Confirm account change",
            13 if google.is_some_and(|s| s.connected)
                && ready
                    .and_then(|a| a.notice)
                    .is_some_and(|s| s.contains("model list")) =>
            {
                "Disconnect Google AI (Antigravity)"
            }
            14 if choice == Some(false) => {
                self.snapshot(ctx, "google-disconnect");
                ""
            }
            15 if self.output.join("google-disconnect.png").is_file() => "Confirm account change",
            16 if google.is_some_and(|s| !s.stored) => "Close settings",
            17 if !app.settings.open && panel.is_none() => return false,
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
            "Native smoke step {} Google account {}",
            self.step, self.answer_step
        );
        true
    }
}
