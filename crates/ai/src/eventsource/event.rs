use std::time::Duration;

#[derive(Default, Debug, Eq, PartialEq, Clone)]
pub struct Event {
    /// Defaults to `"message"` on dispatch
    pub event: String,
    pub data: String,
    /// Last event ID, initially empty
    pub id: String,
    pub retry: Option<Duration>,
}
