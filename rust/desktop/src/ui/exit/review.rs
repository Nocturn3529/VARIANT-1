use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const WAIT: Duration = Duration::from_millis(1500);
pub(super) const RESULT: &str = "desktop:exit:activity:result";
pub(super) const LABELS: [&str; 8] = [
    "Active chats",
    "Queued inputs",
    "Background tasks",
    "Terminals",
    "Processes",
    "Busy Python kernels",
    "Idle Python kernels",
    "Messaging connections",
];
const FIELDS: [&str; 8] = [
    "active_chats",
    "queued_inputs",
    "active_jobs",
    "terminals",
    "processes",
    "busy_kernels",
    "idle_kernels",
    "messaging_active",
];

#[derive(Default, Debug, Eq, PartialEq, Clone, Copy)]
pub(super) struct Local {
    pub drafts: usize,
    pub edits: usize,
    pub pending: usize,
    pub files: usize,
    pub file_busy: bool,
    pub detached: usize,
}

impl Local {
    fn risk(self) -> bool {
        self.drafts > 0 || self.edits > 0 || self.pending > 0 || self.files > 0 || self.file_busy
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) enum Report {
    LocalOnly,
    Missing,
    Counts([u64; 8]),
}

impl Report {
    fn parse(frame: &Value) -> Self {
        if frame["type"] != RESULT
            || frame["ok"] != true
            || frame.as_object().is_none_or(|obj| obj.len() != 11)
        {
            return Self::Missing;
        }
        let mut counts = [0; 8];
        for (i, k) in FIELDS.iter().enumerate() {
            let Some(n) = frame[*k].as_u64() else {
                return Self::Missing;
            };
            counts[i] = n;
        }
        Self::Counts(counts)
    }

    fn clear(self) -> bool {
        self == Self::LocalOnly || self == Self::Counts([0; 8])
    }
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    Checking {
        id: String,
        deadline: Instant,
        activity: Option<Report>,
    },
    Prompt(Report),
    FinishingFile,
    Allowed {
        explicit: bool,
    },
}

#[derive(Default)]
pub(super) struct Review {
    stage: Stage,
    epoch: u64,
    viewer: String,
    saw_work: bool,
    wake: bool,
    sent: bool,
}

impl Review {
    pub fn active(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }
    pub fn checking(&self) -> bool {
        matches!(self.stage, Stage::Checking { .. })
    }
    pub fn finishing_file(&self) -> bool {
        matches!(self.stage, Stage::FinishingFile)
    }
    pub fn report(&self) -> Option<Report> {
        match self.stage {
            Stage::Prompt(result) => Some(result),
            _ => None,
        }
    }
    pub fn wake(&mut self) -> bool {
        std::mem::take(&mut self.wake)
    }
    fn prompt(&mut self, report: Report) {
        self.stage = Stage::Prompt(report);
        self.wake = true;
        self.sent = false;
    }
    pub fn begin(
        &mut self,
        epoch: u64,
        viewer: &str,
        local: Local,
        available: Option<bool>,
        now: Instant,
    ) -> Option<Value> {
        if self.active() {
            return None;
        }
        self.epoch = epoch;
        self.viewer = viewer.into();
        self.saw_work = local.risk();
        match available {
            Some(true) if epoch != 0 => {
                let id = Uuid::new_v4().to_string();
                let cmd = json!({"type":"desktop:exit:activity","request_id":id});
                self.stage = Stage::Checking {
                    id,
                    deadline: now + WAIT,
                    activity: None,
                };
                Some(cmd)
            }
            Some(false) if !self.saw_work => {
                self.stage = Stage::Allowed { explicit: false };
                None
            }
            Some(false) => {
                self.prompt(Report::LocalOnly);
                None
            }
            _ => {
                self.prompt(Report::Missing);
                None
            }
        }
    }
    pub fn receive(&mut self, frame: &Value, now: Instant) {
        if let Stage::Checking {
            id,
            activity,
            deadline,
        } = &mut self.stage
            && frame["type"] == RESULT
            && frame["request_id"].as_str() == Some(id.as_str())
        {
            *activity = Some(if now >= *deadline || activity.is_some() {
                Report::Missing
            } else {
                Report::parse(frame)
            });
        }
    }
    pub fn failed(&mut self) {
        if self.checking() {
            self.prompt(Report::Missing);
        }
    }
    pub fn advance(&mut self, epoch: u64, viewer: &str, local: Local, now: Instant) {
        if !self.active() {
            return;
        }
        self.saw_work |= local.risk();
        let changed = epoch != self.epoch || viewer != self.viewer;
        match &self.stage {
            Stage::FinishingFile if !local.file_busy => {
                if local.files > 0 {
                    self.prompt(Report::LocalOnly);
                } else {
                    self.stage = Stage::Allowed { explicit: true };
                }
            }
            Stage::Checking {
                activity, deadline, ..
            } => {
                let result = if changed || now >= *deadline {
                    Report::Missing
                } else if let Some(value) = activity {
                    *value
                } else {
                    return;
                };
                if !self.saw_work && result.clear() {
                    self.stage = Stage::Allowed { explicit: false };
                } else {
                    self.prompt(result);
                }
            }
            Stage::Allowed { explicit: false } if changed || self.saw_work => {
                self.prompt(Report::Missing)
            }
            Stage::Allowed { explicit: true } if local.file_busy => self.prompt(Report::Missing),
            Stage::Prompt(Report::Counts(_)) if changed => {
                self.stage = Stage::Prompt(Report::Missing)
            }
            _ => (),
        }
    }
    pub fn direct(&mut self, local: Local) {
        *self = Self::default();
        if local.file_busy {
            self.stage = Stage::FinishingFile;
        } else if local.files > 0 {
            self.prompt(Report::LocalOnly);
        } else {
            self.stage = Stage::Allowed { explicit: true };
        }
    }
    pub fn confirm(&mut self, local: Local) {
        if self.report().is_some() && !local.file_busy {
            self.stage = Stage::Allowed { explicit: true };
            self.sent = false;
        }
    }
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
    pub fn permitted(&self) -> bool {
        matches!(self.stage, Stage::Allowed { .. })
    }
    pub fn send_close(&mut self) -> bool {
        self.permitted() && !std::mem::replace(&mut self.sent, true)
    }
}
