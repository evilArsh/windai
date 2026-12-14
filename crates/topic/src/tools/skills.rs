use crate::source::Reader;
use agent::tools::{Result, tool_host};
use serde_json::{Value, json};

pub struct Skills(pub Reader);

#[tool_host(source = "skills")]
impl Skills {
    /// List skills available in this topic.
    #[tool]
    async fn list(&self) -> Result<Value> {
        let skills: Vec<Value> = self
            .0
            .snapshot()
            .modules()
            .flat_map(|(source, module)| {
                module.skills.iter().map(move |skill| {
                    json!({
                        "source": source,
                        "name": skill.name,
                        "description": skill.description,
                        "path": skill.path,
                    })
                })
            })
            .collect();
        Ok(json!({ "skills": skills }))
    }
}
