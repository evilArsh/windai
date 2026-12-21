use module::ResourceKey;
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
