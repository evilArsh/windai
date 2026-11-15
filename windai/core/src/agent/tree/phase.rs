use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOrigin {
    External,
    Ancestor(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Running,
    Suspended,
    WaitingChildren,
    Done,
    Failed,
    Cancelled,
    Aborted,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Running => "running",
            Phase::Suspended => "suspended",
            Phase::WaitingChildren => "waiting_children",
            Phase::Done => "done",
            Phase::Failed => "failed",
            Phase::Cancelled => "cancelled",
            Phase::Aborted => "aborted",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "running" => Phase::Running,
            "suspended" => Phase::Suspended,
            "waiting_children" => Phase::WaitingChildren,
            "done" => Phase::Done,
            "failed" => Phase::Failed,
            "cancelled" => Phase::Cancelled,
            "aborted" => Phase::Aborted,
            _ => return None,
        })
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Phase::Done | Phase::Failed | Phase::Cancelled | Phase::Aborted
        )
    }

    pub fn has_live_job(&self) -> bool {
        matches!(self, Phase::Running)
    }
}
