use super::{ensure, files, json, Config, Context, Instant, Path, Result, Value};
use std::{io, time::Duration};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};

const LIMIT: usize = 1024 * 1024;

struct Driver<'a> {
    config: &'a Config,
    cwd: &'a Path,
    digest: &'a str,
    deadline: Instant,
    cancel: &'a dyn Fn() -> bool,
    budget: usize,
}

impl Driver<'_> {
    fn check(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.deadline && !(self.cancel)(),
            "Grok operation ended"
        );
        Ok(())
    }

    fn start(&self, args: &[&str]) -> Result<Process> {
        self.check()?;
        let mut argv = vec![
            files::text(&self.config.executable)?.to_owned(),
            "agent".into(),
        ];
        argv.extend(args.iter().map(|arg| (*arg).to_string()));
        let spec = SpawnSpec {
            argv,
            cwd: files::text(self.cwd)?.into(),
            env: self.config.environment()?,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        ensure!(
            files::executable(&self.config.executable)? == self.digest,
            "Grok changed"
        );
        self.check()?;
        Ok(Process::spawn(spec)?)
    }

    fn read(&mut self, child: &Process, stream: Stream, buffer: &mut [u8]) -> Result<usize> {
        match child.read(stream, buffer) {
            Ok(count) => {
                self.budget = self.budget.checked_sub(count).context("output too large")?;
                Ok(count)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn tick(&mut self, leader: &Process) -> Result<()> {
        self.check()?;
        ensure!(leader.try_wait()?.is_none(), "leader exited");
        let mut discard = [0; 8192];
        self.read(leader, Stream::Stderr, &mut discard)?;
        self.read(leader, Stream::Stdout, &mut discard)?;
        Ok(())
    }

    fn call(
        &mut self,
        leader: &Process,
        agent: &Process,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let id = super::secret()?;
        let mut input =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","method":method,"params":params,"id":id}))?;
        input.push(b'\n');
        let mut pending = input.as_slice();
        let mut data = Vec::new();
        let mut buf = [0; 16384];
        loop {
            self.tick(leader)?;
            self.read(agent, Stream::Stderr, &mut buf)?;
            if !pending.is_empty() {
                match agent.write(pending) {
                    Ok(0) => anyhow::bail!("Grok input closed"),
                    Ok(n) => pending = &pending[n..],
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let n = self.read(agent, Stream::Stdout, &mut buf)?;
            if n == 0 {
                ensure!(agent.try_wait()?.is_none(), "Grok stopped");
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let mut offset = 0;
            for (i, &byte) in buf[..n].iter().enumerate() {
                if byte != b'\n' {
                    continue;
                }
                data.extend_from_slice(&buf[offset..i]);
                offset = i + 1;
                let row: Value = serde_json::from_slice(&data)?;
                data.clear();
                ensure!(row["jsonrpc"] == "2.0", "invalid response");
                if row.get("method").is_some() {
                    ensure!(
                        row.get("id").is_none() && row["method"].is_string(),
                        "unexpected agent request"
                    );
                    continue;
                }
                ensure!(
                    pending.is_empty()
                        && row["id"] == id
                        && row.get("error").is_none()
                        && row["result"].is_object(),
                    "invalid reply"
                );
                return Ok(row["result"].clone());
            }
            data.extend_from_slice(&buf[offset..n]);
        }
    }
}

impl Config {
    pub(super) fn saved_sessions(
        &self,
        cwd: &Path,
        digest: &str,
        cursor: Option<&str>,
        cancel: impl Fn() -> bool,
    ) -> Result<Value> {
        let mut driver = Driver {
            config: self,
            cwd,
            digest,
            deadline: Instant::now() + Duration::from_secs(30),
            cancel: &cancel,
            budget: LIMIT,
        };
        let directory = tempfile::Builder::new().prefix("v1g-").tempdir()?;
        let socket = directory.path().join("l.sock");
        let name = files::text(&socket)?;
        let leader = driver.start(&[
            "leader",
            "--leader-socket",
            name,
            "--relay-on-demand",
            "--no-auto-update",
            "--no-exit-on-disconnect",
        ])?;
        #[cfg(unix)]
        loop {
            use std::os::unix::fs::FileTypeExt;
            driver.tick(&leader)?;
            match std::fs::symlink_metadata(&socket) {
                Ok(m) => {
                    ensure!(m.file_type().is_socket(), "invalid leader socket");
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e.into()),
            }
        }
        let agent = driver.start(&["--leader", "--leader-socket", name, "stdio"])?;
        let hello = driver.call(
            &leader,
            &agent,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"variant1-peer-receiver","version":"0.2.0"}}),
        )?;
        ensure!(
            hello["protocolVersion"] == 1
                && hello["agentCapabilities"]["sessionCapabilities"]["resume"] == json!({}),
            "incompatible agent"
        );
        let params = cursor.map_or_else(|| json!({}), |value| json!({"cursor":value}));
        let result = driver.call(&leader, &agent, "session/list", params)?;
        driver.check()?;
        Ok(result)
    }
}
