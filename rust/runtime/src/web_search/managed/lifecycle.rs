use super::*;
use profile::PROOF;
use reqwest::blocking::Client;
use std::io::Read;
use std::net::TcpListener;
use std::time::Instant;

const NO_RUNTIME: &str = "A trusted local Docker or Podman runtime is unavailable.";
const UNHEALTHY: &str = "SearXNG did not become healthy at the local endpoint.";

fn client() -> Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(300))
        .timeout(Duration::from_millis(1100))
        .build()
        .context("Cannot initialize the local SearXNG probe.")
}

fn healthy(client: &Client, cfg: &Config) -> bool {
    let Some(addr) = cfg.local else { return false };
    let Ok(response) = client
        .get(format!("http://{addr}/config"))
        .header("Accept", "application/json")
        .send()
    else {
        return false;
    };
    let limit = 1 << 20;
    if response.status() != 200 || response.content_length().is_some_and(|n| n > limit) {
        return false;
    }
    let mut bytes = Vec::new();
    if response.take(limit + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > limit {
        return false;
    }
    serde_json::from_slice::<Value>(&bytes).is_ok_and(|body| {
        body["engines"].is_array()
            && (body["categories"].is_array()
                || body["instance_name"].is_string()
                || body["version"].is_string())
    })
}

impl Inner {
    pub(super) fn runtime(&self, key: &Key) -> Result<&Runtime> {
        self.runtimes
            .iter()
            .find(|r| r.kind == key.kind)
            .context(NO_RUNTIME)
    }

    fn observe(&self, live: &mut Live, key: &Key, cancel: &Cancellation) -> Result<Value> {
        live.running = None;
        ensure!(
            live.launched
                .as_ref()
                .is_none_or(|(expected, _)| expected == key),
            PROOF
        );
        let row = self.profile.inspect(self.runtime(key)?, key, cancel)?;
        if row["State"]["Running"] == true {
            live.running = Some(key.clone());
        } else {
            live.launched = None;
        }
        Ok(row)
    }

    pub(super) fn probe(&self, cfg: &Config, live: &mut Live, cancel: &Cancellation) -> Result<()> {
        ensure!(!cancel.is_cancelled(), CANCELLED);
        live.ready = cfg.local.is_some() && healthy(&client()?, cfg);
        live.running = None;
        if !cfg.managed || cfg.local.is_none() {
            return Ok(());
        }
        match self.profile.record()? {
            Some(key) => {
                self.observe(live, &key, cancel)?;
            }
            None => ensure!(live.launched.is_none(), PROOF),
        }
        Ok(())
    }

    fn wait_ready(
        &self,
        cfg: &Config,
        live: &mut Live,
        key: &Key,
        cancel: &Cancellation,
    ) -> Result<()> {
        let client = client()?;
        let until = Instant::now() + self.ready_timeout;
        loop {
            ensure!(!cancel.is_cancelled(), CANCELLED);
            ensure!(Instant::now() < until, UNHEALTHY);
            if healthy(&client, cfg) {
                self.observe(live, key, cancel)?;
                ensure!(live.running.is_some(), UNHEALTHY);
                ensure!(!cancel.is_cancelled(), CANCELLED);
                live.ready = true;
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(180));
        }
    }

    pub(super) fn start(
        &self,
        cfg: &Config,
        live: &mut Live,
        cancel: &Cancellation,
        review: Option<&Control>,
    ) -> Result<()> {
        ensure!(
            cfg.managed && cfg.local.is_some(),
            "Enable managed SearXNG on a local HTTP loopback endpoint to start a container."
        );
        if let Some(review) = review {
            ensure!(review.record == self.profile.record()?, PROOF);
        }
        self.probe(cfg, live, cancel)?;
        if live.ready {
            return Ok(());
        }
        let lease = match &live.launched {
            Some((_, lease)) => lease.clone(),
            None => self.profile.lock()?,
        };
        let previous = self.profile.record()?;
        ensure!(review.is_none_or(|r| r.record == previous), PROOF);
        let runtime = match &previous {
            Some(key) => self.runtime(key)?,
            None => self.runtimes.first().context(NO_RUNTIME)?,
        };
        let image = runtime.image(&cfg.image, cancel)?;
        if let Some(key) = &previous {
            let row = self.observe(live, key, cancel)?;
            self.profile.matches(&row, cfg, &image)?;
            if live.running.is_some() {
                return self.wait_ready(cfg, live, key, cancel);
            }
        } else {
            ensure!(live.launched.is_none(), PROOF);
            ensure!(
                runtime.inspect(&cfg.name, cancel)?.is_none(),
                "That container name is already in use without a managed ownership record."
            );
        }
        drop(
            TcpListener::bind(cfg.local.context(PROOF)?)
                .context("The local SearXNG port is unavailable.")?,
        );
        let token = profile::secret()?;
        let command = if let Some(key) = &previous {
            ensure!(self.profile.record()?.as_ref() == Some(key), PROOF);
            runtime
                .invoke(&["start", &key.cid], 30, cancel)
                .and_then(|result| {
                    ensure!(
                        result.returncode == 0,
                        "The verified SearXNG container could not be started."
                    );
                    Ok(())
                })
        } else {
            ensure!(self.profile.record()?.is_none(), PROOF);
            self.profile.run(runtime, cfg, &image, &token, cancel)
        };
        let Some(key) = self.profile.record()? else {
            command?;
            bail!(PROOF)
        };
        ensure!(
            previous.as_ref().is_none_or(|expected| expected == &key),
            PROOF
        );
        let row = self
            .profile
            .inspect(runtime, &key, &Cancellation::default())?;
        ensure!(
            previous.is_some() || row["Config"]["Labels"]["com.variant1.launch"] == token,
            PROOF
        );
        if row["State"]["Running"] != true {
            command?;
            bail!("The managed SearXNG container did not stay running.")
        }
        live.running = Some(key.clone());
        live.launched = Some((key.clone(), lease));
        let result = command
            .and_then(|_| self.profile.matches(&row, cfg, &image))
            .and_then(|_| self.wait_ready(cfg, live, &key, cancel));
        if result.is_err() {
            self.stop(cfg,live).context("SearXNG startup failed and shutdown could not be confirmed. Check the managed container.")?;
        }
        result
    }

    pub(super) fn stop(&self, cfg: &Config, live: &mut Live) -> Result<()> {
        self.stop_checked(cfg, live, || Ok(()))
    }

    pub(super) fn stop_checked(
        &self,
        cfg: &Config,
        live: &mut Live,
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !cfg.managed || cfg.local.is_none() {
            return Ok(());
        }
        let previous = live.running.take();
        let expected = live
            .launched
            .as_ref()
            .map(|(key, _)| key)
            .or(previous.as_ref());
        let Some(key) = self.profile.record()? else {
            ensure!(expected.is_none(), PROOF);
            return Ok(());
        };
        ensure!(expected.is_none_or(|expected| expected == &key), PROOF);
        let _lease = match &live.launched {
            Some((_, lease)) => lease.clone(),
            None => self.profile.lock()?,
        };
        let cancel = Cancellation::default();
        let runtime = self.runtime(&key)?;
        self.observe(live, &key, &cancel)?;
        if live.running.is_none() {
            return Ok(());
        }
        verify()?;
        ensure!(self.profile.record()?.as_ref() == Some(&key), PROOF);
        let command = runtime.invoke(&["stop", "--time", "2", &key.cid], 10, &cancel);
        if let Some(row) = runtime.inspect(&key.cid, &cancel)? {
            ensure!(
                runtime::id(&row)? == key.cid && self.profile.record()?.as_ref() == Some(&key),
                PROOF
            );
            if row["State"]["Running"] == true {
                command?;
                bail!("The managed SearXNG container is still running.")
            }
        }
        *live = Live::default();
        Ok(())
    }
}
