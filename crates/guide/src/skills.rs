use serde::Serialize;
use tools::{tool, tool_router};
use topic::Reader;

pub struct Skills(pub Reader);

#[derive(Serialize)]
struct SkillList {
    skills: Vec<SkillInfo>,
}

#[derive(Serialize)]
struct SkillInfo {
    source: String,
    name: String,
    description: String,
    path: String,
}

#[tool_router(host, source = "skills")]
impl Skills {
    #[tool(description = "List this topic's skills and their SKILL.md paths.")]
    fn list(&self) -> SkillList {
        let view = self.0.snapshot();
        let skills = module_skills::iter(&view)
            .map(|skill| SkillInfo {
                source: skill.key.mod_id.to_string(),
                name: skill.key.local_id.clone(),
                description: skill.description.clone(),
                path: skill.path.to_string_lossy().into_owned(),
            })
            .collect();
        SkillList { skills }
    }
}
