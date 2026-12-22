mod app;
mod fs;
mod host;
mod mcp;
mod nodes;
mod registry;
mod runtime;
mod scope;
mod skills;
mod spec;

pub use agent::error::{CoreError as GuideError, Result};
pub use app::{AppRegistry, GuideContributor};
pub use host::{GuideTools, approval_scope};
pub use nodes::AgentTools;
pub use registry::{GuidePage, GuideRegistry};
pub use scope::{SessionMessage, SessionPage, SessionReport, TopicTools};
pub use spec::{MOD_GUIDE, RULE_GUIDE};
