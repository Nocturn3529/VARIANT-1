use super::*;

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_GOOGLE_ACCOUNT").as_deref() == Ok("1")
}

impl Smoke {
    pub(super) fn google_account(&mut self, app: &Desktop, ctx: &Context) -> bool {
        self.legacy_account(app, ctx, crate::accounts::Provider::Google)
    }
}
