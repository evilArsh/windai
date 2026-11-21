use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOrigin {
    External,
    Ancestor(i64),
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    strum::AsRefStr,
    strum::EnumString,
    strum::Display,
    strum::EnumIter,
    Serialize,
    Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Phase {
    Running,
    Suspended,
    Awaiting,
    Done,
    Failed,
    Cancelled,
    Aborted,
}

impl Phase {
    pub fn kind(&self) -> &str {
        self.as_ref()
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

    pub fn accepts_job_report(&self) -> bool {
        matches!(self, Phase::Running)
    }
}
