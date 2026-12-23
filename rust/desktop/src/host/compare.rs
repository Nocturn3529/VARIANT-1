mod process;
mod report;

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Electron,
    Development,
    Standalone,
}

pub(crate) struct Request {
    pub source: Source,
    pub original: PathBuf,
    pub trial: PathBuf,
    pub verify_artifacts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub extended_branches: u64,
    pub rows: Vec<Row>,
    pub artifacts: Option<Artifacts>,
    pub original_jobs: Vec<Jobs>,
    pub trial_jobs: Vec<Jobs>,
    pub original: Vec<&'static str>,
    pub trial: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Jobs {
    pub label: &'static str,
    pub queued: u64,
    pub continuation: u64,
    pub retry: u64,
    pub held: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Artifacts {
    pub original: Option<Files>,
    pub trial: Option<Files>,
    pub rows: Vec<Row>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Files {
    pub objects: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub label: &'static str,
    pub retained: Option<u64>,
    pub added: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub message: &'static str,
}

const INVALID: Failure = Failure {
    message: "The host did not confirm the comparison. Check that the app and host are from the same build.",
};

pub(crate) fn run(request: Request, cancelled: Arc<AtomicBool>) -> Result<Report, Failure> {
    let (bytes, status) = process::inspect(&request, &cancelled)?;
    report::parse(&bytes, status, request.source, request.verify_artifacts)
}

#[cfg(test)]
mod tests;
