use agent::tools::Tool;
use schemars::Schema;

mod fs;
mod skills;

fn descriptor(name: &str, description: &str, input: Schema) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        input: Some(input),
        mode: true,
        fork: false,
        approval: true,
    }
}
