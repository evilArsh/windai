use module::{ResourceCatalog, ResourceKey};
use quick_xml::{SeError, Writer};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Skill {
    pub key: ResourceKey,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SkillCatalog {
    skills: BTreeMap<String, Skill>,
}

impl SkillCatalog {
    pub(crate) fn new(skills: BTreeMap<String, Skill>) -> Self {
        Self { skills }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Skill> {
        self.skills.values()
    }

    pub fn get(&self, id: &str) -> Option<&Skill> {
        self.skills.get(id)
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }
}

#[derive(Serialize)]
struct SkillInfo<'a> {
    #[serde(rename = "@id")]
    id: &'a str,
    description: &'a str,
    path: String,
}

#[derive(Serialize)]
struct Skills<'a> {
    skill: Vec<SkillInfo<'a>>,
}

impl ResourceCatalog for SkillCatalog {
    fn write_prompt(&self, writer: &mut Writer<Vec<u8>>) -> Result<(), SeError> {
        if self.is_empty() {
            return Ok(());
        }
        let skills = Skills {
            skill: self
                .iter()
                .map(|skill| SkillInfo {
                    id: &skill.key.local_id,
                    description: &skill.description,
                    path: skill.path.to_string_lossy().into_owned(),
                })
                .collect(),
        };
        writer.write_serializable("available_skills", &skills)?;
        Ok(())
    }
}
