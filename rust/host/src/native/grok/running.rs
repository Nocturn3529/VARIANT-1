use super::{acp::Leader, ensure, Context, Result};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use variant1_execution_hosts::Stream;
use variant1_runtime::execution::TerminalLease;

#[derive(Default)]
pub(super) struct Runs(Mutex<HashMap<String, Arc<Run>>>);

struct Run {
    terminal: TerminalLease,
    leader: Leader,
}

impl Run {
    fn active(&self) -> bool {
        self.terminal.active() && matches!(self.leader.process.try_wait(), Ok(None))
    }

    fn drain(&self) {
        let mut buf = [0_u8; 16384];
        for stream in [Stream::Stdout, Stream::Stderr] {
            for _ in 0..4 {
                if !matches!(self.leader.process.read(stream,&mut buf), Ok(n) if n>0) {
                    break;
                }
            }
        }
    }
}

impl Runs {
    pub(super) fn vacant(&self, session: &str) -> Result<()> {
        ensure!(
            !self
                .0
                .lock()
                .ok()
                .context("service unavailable")?
                .contains_key(session),
            "Grok session in use"
        );
        Ok(())
    }

    pub(super) fn supervise(
        self: &Arc<Self>,
        session: String,
        leader: Leader,
        terminal: TerminalLease,
        stop: tokio::sync::watch::Sender<bool>,
    ) -> Result<()> {
        let run = Arc::new(Run { leader, terminal });
        {
            let mut active = self.0.lock().ok().context("service unavailable")?;
            ensure!(!active.contains_key(&session), "Grok session in use");
            active.insert(session.clone(), run.clone());
        }
        let shared = self.clone();
        tokio::spawn(async move {
            while !*stop.borrow() && run.active() {
                run.drain();
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            if let Ok(mut active) = shared.0.lock() {
                active.remove(&session);
            }
            let _ = tokio::task::spawn_blocking(move || drop(run)).await;
        });
        Ok(())
    }
}
