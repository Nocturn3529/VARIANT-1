use super::{AssistantTurn, Disposition, HashSet, ResponseError};
use std::fmt;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::native) enum Outcome {
    Stop,
    Tools,
    Empty,
    InvalidTools,
    Truncated,
    TruncatedTools,
    Aborted,
    Cancelled,
    Error,
}

impl Outcome {
    pub(super) fn classify(
        result: Result<&AssistantTurn, ResponseError>,
        mut calls: Option<&mut HashSet<String>>,
    ) -> Self {
        let turn = match result {
            Ok(turn) => turn,
            Err(ResponseError::Cancelled) => return Self::Cancelled,
            Err(_) => return Self::Error,
        };
        match turn.disposition {
            Disposition::Stop if turn.text.trim().is_empty() => Self::Empty,
            Disposition::Stop => Self::Stop,
            Disposition::Tools => {
                if !turn.tool_calls.is_empty()
                    && calls.as_mut().is_some_and(|seen| {
                        let mut batch = HashSet::new();
                        if !turn.tool_calls.iter().all(|call| {
                            call.valid_ipython()
                                && !call.id.is_empty()
                                && call.id.trim() == call.id
                                && !seen.contains(&call.id)
                                && batch.insert(call.id.as_str())
                        }) {
                            return false;
                        }
                        seen.extend(batch.into_iter().map(str::to_owned));
                        true
                    })
                {
                    Self::Tools
                } else {
                    Self::InvalidTools
                }
            }
            Disposition::Truncated => Self::Truncated,
            Disposition::TruncatedTools => Self::TruncatedTools,
            Disposition::Error => Self::Error,
            Disposition::Aborted => Self::Aborted,
        }
    }

    pub(in crate::native) fn succeeded(self) -> bool {
        matches!(self, Self::Tools | Self::Stop)
    }

    pub(in crate::native) fn status(self) -> &'static str {
        match self {
            Self::Tools | Self::Stop => "succeeded",
            Self::Cancelled | Self::Aborted => "cancelled",
            _ => "failed",
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TruncatedTools => "The model reached its output limit during a tool request. No calls from that response ran.",
            Self::Truncated => "The model reached its output limit before completing the reply.",
            Self::InvalidTools => "The model returned an invalid or duplicate tool request. No calls from that response ran.",
            Self::Empty => "The model returned an empty reply.",
            Self::Aborted => "The provider stopped the response before it finished.",
            _ => "The model request did not complete.",
        })
    }
}

impl std::error::Error for Outcome {}
