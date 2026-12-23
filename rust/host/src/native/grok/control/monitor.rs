use super::super::acp::Agent;
use super::permission::Inbox;
use super::{ensure, secret, Claim, Config, Endpoint, Instant, Result, Route, Value};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle};
use variant1_execution_hosts::Stream;

pub(super) struct Attached {
    pub inbox: Inbox,
    pub id: String,
    pub route: Route,
    close: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.close.store(true, Ordering::Release);
    }
}

impl Attached {
    pub fn start(
        route: Route,
        endpoint: Endpoint,
        config: Config,
        agent: Agent,
        claim: Claim,
        stop: watch::Sender<bool>,
    ) -> Result<Self> {
        let id = secret()?;
        let close = Arc::new(AtomicBool::new(false));
        let signal = close.clone();
        let owner = route.clone();
        let inbox = Inbox::default();
        let mailbox = inbox.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _claim = claim;
            let _ = monitor(agent, &owner, &endpoint, &config, mailbox, || {
                signal.load(Ordering::Acquire) || *stop.borrow()
            });
            signal.store(true, Ordering::Release);
        });
        Ok(Self {
            inbox,
            id,
            route,
            close,
            task: Some(task),
        })
    }

    pub fn live(&self) -> bool {
        self.route.scope.upgrade().is_some()
            && !self.close.load(Ordering::Acquire)
            && self.task.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub async fn close(mut self) -> Result<()> {
        self.close.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            tokio::time::timeout(Duration::from_secs(4), task).await??;
        }
        Ok(())
    }
}

fn monitor(
    mut agent: Agent,
    owner: &Route,
    endpoint: &Endpoint,
    config: &Config,
    inbox: Inbox,
    stopped: impl Fn() -> bool,
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut next = Instant::now();
    let mut buf = [0u8; 16384];
    while !stopped() && owner.scope.upgrade().is_some() {
        if Instant::now() >= next {
            ensure!(
                owner.verify(config)? == *endpoint && agent.process.try_wait()?.is_none(),
                "changed controller"
            );
            next = Instant::now() + Duration::from_millis(500);
        }
        for stream in [Stream::Stderr, Stream::Stdout] {
            match agent.process.read(stream, &mut buf) {
                Ok(0) if stream == Stream::Stdout => return Ok(()),
                Ok(n) if stream == Stream::Stdout => agent.tail.extend_from_slice(&buf[..n]),
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(agent.tail.len() <= 1024 * 1024, "agent output too large");
        if let Some(end) = agent.tail.iter().rposition(|&b| b == b'\n') {
            for line in agent.tail[..end].split(|&b| b == b'\n') {
                let row: Value = serde_json::from_slice(line)?;
                ensure!(
                    row["jsonrpc"] == "2.0" && row["method"].is_string(),
                    "unexpected request"
                );
                if row.get("id").is_some() {
                    inbox.receive(owner, line, &row, &mut seen)?;
                }
            }
            agent.tail.drain(..=end);
        }
        if let Some(decision) = inbox.next()? {
            ensure!(
                owner.verify(config)? == *endpoint
                    && agent.process.try_wait()?.is_none()
                    && !stopped()
                    && owner.scope.upgrade().is_some()
                    && !decision.done.is_closed()
                    && Instant::now() < decision.until,
                "review expired"
            );
            ensure!(
                agent.process.write(&decision.payload)? == decision.payload.len(),
                "short reply"
            );
            let _ = decision.done.send(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
