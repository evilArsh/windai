use agent::handler::AgentHandle;
use std::path::PathBuf;

pub struct Topic {
    pub workspace: PathBuf,
    agent: AgentHandle,
}

impl Topic {
    // pub fn new() -> Self {
    //     Self {
    //         workspace: (),
    //         agent: (),
    //     }
    // }
}
