use module::{ResourceCatalog, ResourceKey};
use quick_xml::{SeError, Writer};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Prompt {
    pub key: ResourceKey,
    pub content: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PromptCatalog {
    prompts: BTreeMap<String, Prompt>,
}

impl PromptCatalog {
    pub(crate) fn new(prompts: BTreeMap<String, Prompt>) -> Self {
        Self { prompts }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Prompt> {
        self.prompts.values()
    }

    pub fn get(&self, id: &str) -> Option<&Prompt> {
        self.prompts.get(id)
    }

    pub fn is_empty(&self) -> bool {
        self.prompts.is_empty()
    }

    pub fn len(&self) -> usize {
        self.prompts.len()
    }
}

#[derive(Serialize)]
struct Instruction<'a> {
    #[serde(rename = "@id")]
    id: &'a str,
    #[serde(rename = "$text")]
    text: &'a str,
}

impl ResourceCatalog for PromptCatalog {
    fn write_prompt(&self, writer: &mut Writer<Vec<u8>>) -> Result<(), SeError> {
        for prompt in self.iter() {
            let instruction = Instruction {
                id: &prompt.key.local_id,
                text: &prompt.content,
            };
            writer.write_serializable("instructions", &instruction)?;
        }
        Ok(())
    }
}
