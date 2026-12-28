use super::*;
use crate::accounts::{Action, Provider, Stage};

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_WORKSPACE_ACCOUNT").as_deref() == Ok("1")
}

impl Smoke {
    pub(super) fn workspace_account(&mut self, app: &Desktop, ctx: &Context) -> bool {
        self.legacy_account(app, ctx, Provider::Workspace)
    }

    pub(super) fn legacy_account(
        &mut self,
        app: &Desktop,
        ctx: &Context,
        provider: Provider,
    ) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel.filter(|a| matches!(a.stage, Stage::Ready));
        let status = ready.and_then(|a| a.status(provider));
        let (snapshot, review) = match provider {
            Provider::Workspace => ("workspace-review", "workspace-disconnect"),
            Provider::Google => ("google-review", "google-disconnect"),
            _ => unreachable!(),
        };
        let target = format!("Disconnect {}", provider.label());
        let hit=match self.answer_step {
            0=>"Settings",
            1=>"Account settings",
            2 if ready.is_some()=>{
                assert!(status.is_none());
                if self.step==32 {"Close settings"} else {"Refresh accounts"}
            }
            3 if self.step==32 && !app.settings.open=>return false,
            _ if self.step==32=>return true,
            3 if status.is_some_and(|s|s.available && s.stored && !s.connected && !s.usable) => {
                assert!(!app.manager.targets.contains_key(provider.label()));
                self.snapshot(ctx,snapshot);""
            }
            4 if self.output.join(format!("{snapshot}.png")).is_file()=>&target,
            5 if panel.is_some_and(|a|matches!(&a.stage,Stage::Review(r) if r.action==Action::Disconnect && r.provider==provider))=>{
                self.snapshot(ctx,review);""
            }
            6 if self.output.join(format!("{review}.png")).is_file()=>"Confirm account change",
            7 if ready.is_some() && status.is_none()=>{
                if provider==Provider::Workspace{
                    assert!(ready.and_then(|a|a.notice).is_some_and(|s|s.contains("unconfirmed")));
                }
                "Close settings"
            }
            8 if !app.settings.open && panel.is_none()=>return false,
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
            "Native smoke step {} {} account {}",
            self.step,
            provider.label(),
            self.answer_step
        );
        true
    }
}
