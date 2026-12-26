use super::{Config, Installation, Shared};
use anyhow::Result;
use serde_json::Value;

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(target_os = "macos")]
use {
    super::{mac::Daemon, protocol::Proxy},
    anyhow::{ensure, Context},
};

pub(super) struct Session {
    #[cfg(target_os = "macos")]
    connection: Option<(Proxy, Daemon)>,
}

#[cfg(not(target_os = "macos"))]
impl Session {
    pub(super) fn open(
        _: &Config,
        _: &Installation,
        _: &Shared,
        _: &dyn Fn() -> bool,
    ) -> Result<Self> {
        anyhow::bail!("Desktop actions are unavailable on this platform.")
    }
    pub(super) fn call(
        &mut self,
        _: &str,
        _: &Value,
        _: &Shared,
        _: &dyn Fn() -> bool,
        _: &mut bool,
    ) -> Result<Value> {
        anyhow::bail!("Desktop actions are unavailable on this platform.")
    }
}

#[cfg(target_os = "macos")]
fn admitted(driver: &Installation, shared: &Shared, cancelled: &dyn Fn() -> bool) -> Result<()> {
    ensure!(
        !shared.closed() && !cancelled(),
        "Desktop operation interrupted."
    );
    let state = shared.state();
    ensure!(
        state.probed.as_ref() == Some(driver)
            && !state.waiting
            && state.error.is_none()
            && state.grants.complete(),
        "Confirm CuaDriver permissions in Settings before using desktop control."
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn recheck(
    proxy: &mut Proxy,
    driver: &Installation,
    shared: &Shared,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    admitted(driver, shared, cancelled)?;
    let grants = proxy.permissions(shared, cancelled)?;
    {
        let mut state = shared.state();
        ensure!(
            state.probed.as_ref() == Some(driver)
                && !state.waiting
                && state.error.is_none()
                && state.grants.complete(),
            "Desktop control permissions changed."
        );
        state.grants = grants;
    }
    admitted(driver, shared, cancelled)
}

#[cfg(target_os = "macos")]
impl Session {
    pub(super) fn open(
        config: &Config,
        driver: &Installation,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        admitted(driver, shared, cancelled)?;
        ensure!(
            config.platform == "darwin"
                && driver.version == crate::DRIVER_VERSION
                && config.resolve().as_ref().ok() == Some(driver),
            "Check the pinned CuaDriver installation."
        );
        let (mut proxy, daemon) = Daemon::connect(config, driver, shared, cancelled)?;
        recheck(&mut proxy, daemon.installation()?, shared, cancelled)?;
        daemon.installation()?;
        Ok(Self {
            connection: Some((proxy, daemon)),
        })
    }

    pub(super) fn call(
        &mut self,
        name: &str,
        args: &Value,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
        queued: &mut bool,
    ) -> Result<Value> {
        let result = (|| {
            ensure!(
                !name.is_empty()
                    && name.len() <= 64
                    && name != "check_permissions"
                    && name
                        .bytes()
                        .all(|c| c == b'_' || c.is_ascii_lowercase() || c.is_ascii_digit())
                    && args.is_object()
                    && args.get("prompt").is_none(),
                "Invalid desktop action."
            );
            let (proxy, daemon) = self
                .connection
                .as_mut()
                .context("Desktop session has ended.")?;
            recheck(proxy, daemon.installation()?, shared, cancelled)?;
            admitted(daemon.installation()?, shared, cancelled)?;
            proxy.call(name, args, shared, cancelled, queued)
        })();
        if result.is_err() {
            self.connection.take();
        }
        result
    }
}

#[cfg(target_os = "macos")]
impl Drop for Session {
    fn drop(&mut self) {
        self.connection.take();
    }
}
