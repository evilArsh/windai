use crate::source::Reader;
use serde::Serialize;
use tools::{tool, tool_router};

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
        let skills = self
            .0
            .snapshot()
            .modules()
            .flat_map(|(source, module)| {
                module.skills.iter().map(move |skill| SkillInfo {
                    source: source.to_owned(),
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    path: skill.path.clone(),
                })
            })
            .collect();
        SkillList { skills }
    }
}
