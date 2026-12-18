use super::*;
use crate::accounts::{
    Stage,
    access::{Key, Scopes},
};
use serde_json::{Value, json};

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_ACCESS").as_deref() == Ok("1")
}

pub(super) fn reply(cmd: &Value, step: u8) -> Option<Value> {
    assert!(enabled(), "Unexpected credential settings request");
    Smoke::load()
        .expect("Isolated access fixture")
        .fixture_root();
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step == 0 {
        assert_eq!(
            cmd,
            &json!({"type":"credentials:access:get","request_id":id})
        );
        return None;
    }
    assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    assert!(step <= 6, "Credential access replayed");
    let operation = (step - 1) / 2;
    if step % 2 == 1 {
        let revision = cmd["expected_revision"].as_str().unwrap();
        assert_eq!(revision.len(), 64);
        if operation > 0 {
            assert_eq!(revision, operation.to_string().repeat(64));
        }
        assert_eq!(
            cmd,
            &json!({"type":"credentials:access:set","request_id":id,
            "approved":true,"expected_revision":revision,
            "mode":(["create","use_existing","disable"][operation as usize]),
            "models":operation==0,"services":operation==1})
        );
        return Some(json!({"type":"credentials:access:saved","request_id":id,"ok":true}));
    }
    assert_eq!(
        cmd,
        &json!({"type":"credentials:access:get","request_id":id})
    );
    Some(json!({"type":"credentials:access","request_id":id,
        "access":{"source":"profile","key_state":"usable","can_edit":true,
        "may_create":false,"may_use_existing":true,"review_required":false,"restart_required":operation!=2,
        "saved":{"models":operation==0,"services":operation==1},
        "current":{"models":false,"services":false},"revision":(operation+1).to_string().repeat(64)}}))
}

impl Smoke {
    pub(super) fn access(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let stage = panel.map(|p| &p.stage);
        let edit = if let Some(Stage::EditAccess(edit)) = stage {
            Some(edit)
        } else {
            None
        };
        let review = matches!(stage, Some(Stage::ReviewAccess { .. }));
        let ready = matches!(stage, Some(Stage::Ready));
        assert!(!matches!(stage, Some(Stage::AccessUnavailable)));
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if ready => "Credential access…",
            3 if edit.is_some() => {
                let status = &edit.unwrap().status;
                assert!(status.key_state == Key::Absent && status.can_grant());
                assert!(status.saved == Scopes::default() && status.current == Scopes::default());
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Model providers"
                }
            }
            4 if self.step == 32 && panel.is_none() && !app.settings.open => return false,
            4 if edit.is_some_and(|e| e.next.models) => "Review changes…",
            5 if review => {
                self.snapshot(ctx, "access-review");
                ""
            }
            6 if self.output.join("access-review.png").is_file() => "Cancel",
            7 if edit.is_some() => "Review changes…",
            8 if review => "Create key and save",
            9 if edit.is_some_and(|e| {
                e.status.saved.models && e.status.restart_required && !e.status.current.models
            }) =>
            {
                self.snapshot(ctx, "access-saved");
                ""
            }
            10 if self.output.join("access-saved.png").is_file() => "Connected services",
            11 if edit.is_some_and(|e| e.next.services) => "Model providers",
            12 if edit.is_some_and(|e| !e.next.models) => "Review changes…",
            13 if review => "Save access",
            14 if edit.is_some_and(|e| {
                e.status.saved.services && !e.status.saved.models && e.status.restart_required
            }) =>
            {
                "Connected services"
            }
            15 if edit.is_some_and(|e| e.next == Scopes::default()) => "Review changes…",
            16 if review => "Disable access",
            17 if edit.is_some_and(|e| {
                e.status.saved == Scopes::default() && !e.status.restart_required
            }) =>
            {
                "Back to accounts"
            }
            18 if ready => "Close settings",
            19 if !app.settings.open && panel.is_none() => return false,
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
            "Native smoke step {} credential access {}",
            self.step, self.answer_step
        );
        true
    }
}
