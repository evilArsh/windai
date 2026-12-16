use super::Loaded;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Prompt,
    Skill,
    Mcp,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceInfo {
    pub source: String,
    pub kind: ResourceKind,
    pub name: String,
    pub description: Option<String>,
}

impl Loaded {
    pub fn resources(&self) -> impl Iterator<Item = ResourceInfo> {
        let source = self.info().name;
        let entry = move |kind, name, description| ResourceInfo {
            source: source.clone(),
            kind,
            name,
            description,
        };
        self.prompts
            .iter()
            .map(move |p| (ResourceKind::Prompt, p.id.clone(), None))
            .chain(self.skills.iter().map(|s| {
                (
                    ResourceKind::Skill,
                    s.name.clone(),
                    Some(s.description.clone()),
                )
            }))
            .chain(
                self.mcp
                    .iter()
                    .map(|s| (ResourceKind::Mcp, s.name.clone(), s.description.clone())),
            )
            .map(move |(kind, name, description)| entry(kind, name, description))
    }
}
