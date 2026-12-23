use super::*;
use crate::accounts::{
    Provider, Stage,
    workspace::{self, DEVICE, ID},
};
use serde_json::{Value, json};

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_WORKSPACE_ACCOUNT").as_deref() == Ok("1")
}

pub(super) fn reply(cmd: &Value, step: u8, pending: &mut Option<String>) -> Option<Value> {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step > 0 {
        assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    }
    match step {
        0 | 1 | 4 | 5 | 7 => {
            assert!(cmd == &json!({"type":"config:get","request_id":id}));
            assert!(pending.is_none());
            if step == 0 && !cfg!(feature = "bundled") {
                return None;
            }
            Some(workspace::fixture(
                id,
                step == 5,
                match step {
                    5 => 18,
                    7 => 19,
                    _ => 17,
                },
            ))
        }
        2 => {
            assert!(
                cmd == &json!({"type":"cloud:oauth:start","provider":ID,"request_id":id,
                "expected_revision":17,"open_browser":false})
            );
            assert!(pending.replace(id.into()).is_none());
            Some(
                json!({"type":"cloud:oauth:pending","provider":ID,"request_id":id,
                "verification_url":format!("{DEVICE}?code=TEST-1234"),"user_code":"TEST-1234","expires_in":180}),
            )
        }
        3 => {
            assert!(cmd == &json!({"type":"cloud:oauth:cancel","provider":ID,"request_id":id}));
            assert!(pending.take().as_deref() == Some(id));
            Some(
                json!({"type":"cloud:oauth:cancelled","provider":ID,"request_id":id,"cancelled":true}),
            )
        }
        6 => {
            assert!(
                cmd == &json!({"type":"cloud:oauth:disconnect","provider":ID,"request_id":id,"expected_revision":18})
            );
            Some(
                json!({"type":"cloud:oauth:disconnected","provider":ID,"request_id":id,"revoked":false}),
            )
        }
        _ => panic!("Unexpected workspace action"),
    }
}

impl Smoke {
    pub(super) fn workspace_account(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel.filter(|a| matches!(a.stage, Stage::Ready));
        let workspace = ready.and_then(|a| a.status(Provider::Workspace));
        let reviewing = panel.is_some_and(|a| matches!(a.stage, Stage::Review(_)));
        let hit=match self.answer_step {
            0=>"Settings",
            1=>"Account settings",
            2 if ready.is_some()=>{
                assert!(workspace.is_some_and(|s|s.available && !s.stored && !s.connected),"Expected passive workspace metadata");
                if self.step==32 {"Close settings"} else {"Refresh accounts"}
            }
            3 if self.step==32 && !app.settings.open=>return false,
            _ if self.step==32=>return true,
            3 if workspace.is_some_and(|s|!s.stored)=>"OpenCode Go Workspace",
            4 if reviewing=>{self.snapshot(ctx,"workspace-review");""}
            5 if self.output.join("workspace-review.png").is_file()=>"Confirm account change",
            6 if panel.is_some_and(|a|matches!(&a.stage,Stage::Waiting{verification:Some(v),..} if v.code.as_deref().map(String::as_str)==Some("TEST-1234")))=>{
                self.snapshot(ctx,"workspace-device");""
            }
            7 if self.output.join("workspace-device.png").is_file()=>"Cancel sign-in",
            8 if workspace.is_some_and(|s|!s.stored)=>"Refresh accounts",
            9 if workspace.is_some_and(|s|s.connected)=>"Disconnect OpenCode Go Workspace",
            10 if reviewing=>"Confirm account change",
            11 if workspace.is_some_and(|s|!s.stored) => {
                assert!(ready.and_then(|a|a.notice).is_some_and(|s|s.contains("unconfirmed")));
                "Close settings"
            }
            12 if !app.settings.open && panel.is_none()=>return false,
            _=>return true,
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
            "Native smoke step {} Workspace account {}",
            self.step, self.answer_step
        );
        true
    }
}
