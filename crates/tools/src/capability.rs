/// Call options the host exposes to the model
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumIter, strum::AsRefStr)]
#[strum(serialize_all = "snake_case")]
pub enum Capability {
    Mode,
    Fork,
    Approval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToolCapabilities(u64);

impl ToolCapabilities {
    pub const NONE: Self = Self(0);
    pub const STANDARD: Self = Self::NONE.with(Capability::Mode).with(Capability::Approval);
    pub const MODEL: Self = Self::STANDARD.with(Capability::Fork);

    pub const fn contains(self, capability: Capability) -> bool {
        self.0 & (1 << capability as u8) != 0
    }

    #[must_use]
    pub const fn with(self, capability: Capability) -> Self {
        Self(self.0 | (1 << capability as u8))
    }

    #[must_use]
    pub const fn without(self, capability: Capability) -> Self {
        Self(self.0 & !(1 << capability as u8))
    }
}
