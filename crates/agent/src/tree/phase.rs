use serde::{Deserialize, Serialize};

#[derive(
    Default,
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
    #[default]
    Idle,
    Running,
    Suspended,
    Awaiting,
    Done,
    Aborted,
}

impl Phase {
    pub fn kind(&self) -> &str {
        self.as_ref()
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Running | Self::Awaiting | Self::Suspended)
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Phase::Running)
    }

    pub fn is_suspended(&self) -> bool {
        matches!(self, Phase::Suspended)
    }

    pub fn is_awaiting(&self) -> bool {
        matches!(self, Phase::Awaiting)
    }

    pub fn is_done(&self) -> bool {
        matches!(self, Phase::Done)
    }

    pub fn is_terminal(&self) -> bool {
        self.is_done() || self.is_aborted()
    }

    pub fn is_aborted(&self) -> bool {
        matches!(self, Phase::Aborted)
    }
}
