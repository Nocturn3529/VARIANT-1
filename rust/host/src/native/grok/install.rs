use super::{ensure, files, Config, Context, Instant, PathBuf, Result, Review, Value, PLUGIN};
use std::{collections::BTreeMap, time::Duration};
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    SpawnSpec, Transport,
};

pub(super) enum Failure {
    Rejected,
    Unconfirmed,
}

struct Setup<'a> {
    config: &'a Config,
    review: &'a Review,
    deadline: Instant,
    cancel: &'a dyn Fn() -> bool,
    changed: bool,
}

impl Config {
    pub(super) fn install(
        &self,
        review: Review,
        cancel: impl Fn() -> bool,
    ) -> std::result::Result<(), Failure> {
        let mut setup = Setup {
            config: self,
            review: &review,
            deadline: Instant::now() + Duration::from_secs(30),
            cancel: &cancel,
            changed: false,
        };
        setup.run().map_err(|_| {
            if setup.changed {
                Failure::Unconfirmed
            } else {
                Failure::Rejected
            }
        })
    }

    pub(super) fn environment(&self) -> Result<BTreeMap<String, String>> {
        let mut env = BTreeMap::new();
        let home = files::text(&self.home)?.to_owned();
        env.insert("GROK_HOME".into(), home.clone());
        env.insert("HOME".into(), home);
        #[cfg(unix)]
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        #[cfg(windows)]
        if let Ok(root) = std::env::var("SystemRoot") {
            env.insert("SystemRoot".into(), root);
        }
        Ok(env)
    }
}

impl Setup<'_> {
    fn stopped(&self) -> bool {
        (self.cancel)() || self.review.scope.upgrade().is_none() || Instant::now() >= self.deadline
    }

    fn command(&self, args: &[&str]) -> Result<Vec<u8>> {
        let c = self.config;
        ensure!(
            !self.stopped() && files::executable(&c.executable)? == self.review.state.digest,
            "changed Grok"
        );
        let mut argv = vec![files::text(&c.executable)?.to_owned(), "plugin".into()];
        argv.extend(args.iter().map(|s| s.to_string()));
        let spec = SpawnSpec {
            argv,
            cwd: files::text(&c.home)?.into(),
            env: c.environment()?,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        let limits = Limits {
            timeout: self.deadline.saturating_duration_since(Instant::now()),
            max_stdout_bytes: 512000,
            max_stderr_bytes: 65536,
            terminate_on_overflow: true,
        };
        let result = run_bounded(spec, &[], &limits, || self.stopped())?;
        ensure!(
            !self.stopped()
                && result.returncode == 0
                && !result.output_limit_exceeded()
                && !result.timed_out
                && !result.cancelled,
            "Grok command failed"
        );
        Ok(result.stdout)
    }

    fn inventory(&self) -> Result<Option<PathBuf>> {
        let rows: Vec<Value> = serde_json::from_slice(&self.command(&["list", "--json"])?)?;
        let mut matched = None;
        for item in rows {
            let name = item["name"].as_str().context("invalid plugin")?;
            if !name.eq_ignore_ascii_case(PLUGIN) {
                continue;
            }
            ensure!(
                matched.is_none()
                    && name == PLUGIN
                    && item["source"] == files::text(&self.config.source())?,
                "plugin conflict"
            );
            let path = PathBuf::from(item["path"].as_str().context("invalid target")?);
            self.config.target(&path)?;
            matched = Some(path);
        }
        Ok(matched)
    }

    fn run(&mut self) -> Result<()> {
        let c = self.config;
        let prior = &self.review.state;
        ensure!(
            !self.stopped() && Instant::now() < self.review.deadline && c.snapshot()? == *prior,
            "stale setup"
        );
        let _guard = c.lock()?;
        ensure!(
            c.snapshot()? == *prior && Instant::now() < self.review.deadline,
            "changed before list"
        );
        let found = self.inventory()?;
        ensure!(
            found.as_ref().is_none_or(|path| !prior.previous.is_empty()
                && prior.target.as_ref().is_none_or(|target| target == path))
                && (found.is_some() || prior.target.is_none()),
            "changed registry"
        );
        ensure!(
            c.snapshot()? == *prior && !self.stopped(),
            "changed during list"
        );
        let desired = c.definition(&self.review.profile);
        self.changed = true;
        if prior.previous.is_empty() {
            c.create_source(&desired)?;
        }
        let target = if let Some(path) = found {
            path
        } else {
            self.command(&["install", "--trust", files::text(&c.source())?])?;
            self.inventory()?.context("no installed plugin")?
        };
        ensure!(!self.stopped(), "setup cancelled");
        c.update(&target, prior, &desired)?;
        c.receipt(&target, &self.review.profile, &desired)?;
        self.command(&["enable", PLUGIN])?;
        ensure!(
            c.snapshot()?.previous == self.review.profile,
            "installation changed"
        );
        Ok(())
    }
}
