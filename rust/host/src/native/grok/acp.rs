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
    tail: Vec<u8>,
}

impl Driver<'_> {
    fn initialize(&mut self, leader: Option<&Process>, agent: &Process) -> Result<()> {
        let hello = self.call(
            leader,
            agent,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"variant1-peer-receiver","version":"0.2.0"}}),
        )?;
        ensure!(
            hello["protocolVersion"] == 1
                && hello["agentCapabilities"]["sessionCapabilities"]["resume"] == json!({}),
            "incompatible agent"
        );
        Ok(())
    }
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
        leader: Option<&Process>,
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
        let mut tail = std::mem::take(&mut self.tail);
        let mut buf = [0; 16384];
        loop {
            if let Some(owner) = leader {
                self.tick(owner)?;
            } else {
                self.check()?;
            }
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
            let n = if tail.is_empty() {
                self.read(agent, Stream::Stdout, &mut buf)?
            } else {
                let n = tail.len();
                buf[..n].copy_from_slice(&tail);
                tail.clear();
                n
            };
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
                self.tail.extend_from_slice(&buf[offset..n]);
                return Ok(row["result"].clone());
            }
            data.extend_from_slice(&buf[offset..n]);
        }
    }
}

pub(super) struct Controller<'a> {
    agent: Process,
    leader: Process,
    directory: tempfile::TempDir,
    driver: Driver<'a>,
}

pub(super) struct Leader {
    pub process: Process,
    pub directory: tempfile::TempDir,
}

impl Controller<'_> {
    pub(super) fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let result = self
            .driver
            .call(Some(&self.leader), &self.agent, method, params)?;
        self.driver.check()?;
        Ok(result)
    }

    pub(super) fn list(&mut self, cursor: Option<&str>) -> Result<Value> {
        let params = cursor.map_or_else(|| json!({}), |token| json!({"cursor":token}));
        self.request("session/list", params)
    }

    pub(super) fn release(self) -> Leader {
        Leader {
            process: self.leader,
            directory: self.directory,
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
        self.controller(cwd, digest, &cancel)?.list(cursor)
    }

    pub(super) fn controller<'a>(
        &'a self,
        cwd: &'a Path,
        digest: &'a str,
        cancel: &'a dyn Fn() -> bool,
    ) -> Result<Controller<'a>> {
        let mut driver = Driver {
            config: self,
            cwd,
            digest,
            deadline: Instant::now() + Duration::from_secs(30),
            cancel,
            budget: LIMIT,
            tail: Vec::new(),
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
        driver.initialize(Some(&leader), &agent)?;
        Ok(Controller {
            agent,
            leader,
            directory,
            driver,
        })
    }
}

pub(super) struct Agent {
    pub process: Process,
    pub tail: Vec<u8>,
}

impl Config {
    pub(super) fn attach(
        &self,
        socket: &Path,
        cwd: &Path,
        session: &str,
        digest: &str,
        valid: &dyn Fn() -> bool,
    ) -> Result<Agent> {
        let next = std::cell::Cell::new(Instant::now());
        let cancelled = || {
            if Instant::now() < next.get() {
                return false;
            }
            next.set(Instant::now() + Duration::from_millis(250));
            !valid()
        };
        let mut driver = Driver {
            config: self,
            cwd,
            digest,
            deadline: Instant::now() + Duration::from_secs(30),
            cancel: &cancelled,
            budget: LIMIT,
            tail: Vec::new(),
        };
        let agent =
            driver.start(&["--leader", "--leader-socket", files::text(socket)?, "stdio"])?;
        driver.initialize(None, &agent)?;
        ensure!(valid(), "changed before listing sessions");
        let list = driver.call(None, &agent, "_x.ai/sessions/list", json!({}))?;
        let sessions = list["result"]["sessions"]
            .as_array()
            .context("missing live roster")?;
        let mut candidates = sessions.iter().filter(|s| s["sessionId"] == session);
        let row = candidates.next().context("session not resident")?;
        ensure!(
            row["resident"] == true
                && candidates.next().is_none()
                && row["cwd"] == files::text(cwd)?,
            "unverified session"
        );
        ensure!(valid(), "changed before resuming session");
        let result = driver.call(
            None,
            &agent,
            "session/resume",
            json!({"sessionId":session,"cwd":cwd,"mcpServers":[]}),
        )?;
        ensure!(
            result.get("sessionId").is_none_or(|v| v == session),
            "wrong session"
        );
        driver.check()?;
        Ok(Agent {
            process: agent,
            tail: driver.tail,
        })
    }
}
