use agent::context::{Contexts, Kind, PromptChanges, PromptSources};
use agent::handler::PreparedPrompt;
use module::{Loaded, View};
use quick_xml::se;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ptr;

#[derive(Serialize)]
struct Instruction<'a> {
    #[serde(rename = "@id")]
    id: &'a str,
    #[serde(rename = "$text")]
    text: &'a str,
}

#[derive(Serialize)]
struct Skill<'a> {
    #[serde(rename = "@id")]
    id: &'a str,
    name: &'a str,
    description: &'a str,
    path: &'a str,
}

#[derive(Serialize)]
struct Skills<'a> {
    skill: Vec<Skill<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Added,
    Modified,
    Removed,
}

#[derive(Serialize)]
struct Module<'a> {
    #[serde(rename = "@action", skip_serializing_if = "Option::is_none")]
    action: Option<Action>,
    #[serde(rename = "@source")]
    source: &'a str,
    instructions: Vec<Instruction<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    available_skills: Option<Skills<'a>>,
}

impl<'a> Module<'a> {
    fn new(source: &'a str, data: Option<&'a Loaded>, action: Option<Action>) -> Self {
        let instructions = data
            .into_iter()
            .flat_map(|m| &m.prompts)
            .map(|item| Instruction {
                id: &item.id,
                text: &item.content,
            })
            .collect();
        let available_skills = data.filter(|m| !m.skills.is_empty()).map(|m| Skills {
            skill: m
                .skills
                .iter()
                .map(|s| Skill {
                    id: &s.name,
                    name: &s.name,
                    description: &s.description,
                    path: &s.path,
                })
                .collect(),
        });
        Self {
            action,
            source,
            instructions,
            available_skills,
        }
    }
}

#[derive(Serialize)]
enum Document<'a> {
    #[serde(rename = "resources")]
    Full {
        cwd: &'a str,
        module: Vec<Module<'a>>,
    },
    #[serde(rename = "system-reminder")]
    Delta { module: Vec<Module<'a>> },
}

fn xml(document: Document<'_>) -> Option<String> {
    match se::to_string(&document) {
        // XML parsers normalize literal carriage returns to line feeds
        Ok(text) => Some(text.replace('\r', "&#13;")),
        Err(error) => {
            log::error!("cannot serialize resource prompt: {error}");
            None
        }
    }
}

pub struct Resources {
    sources: Option<PromptSources>,
}

impl Resources {
    pub fn new(view: &View, previous: Option<(&View, &Self)>) -> Self {
        let sources = view
            .modules()
            .map(|(source, m)| {
                if let Some((old, resources)) = previous
                    && old.get(source).is_some_and(|loaded| ptr::eq(loaded, m))
                    && let Some(digest) = resources.sources.as_ref().and_then(|map| map.get(source))
                {
                    return Some((source.to_owned(), *digest));
                }
                let module = Module::new(source, Some(m), None);
                let bytes = serde_json::to_vec(&module)
                    .map_err(|error| {
                        log::error!("cannot encode resource digest: {error}");
                    })
                    .ok()?;
                Some((source.to_owned(), Sha256::digest(bytes).into()))
            })
            .collect();
        Self { sources }
    }

    pub fn prepare(&self, view: &View, history: &Contexts, cwd: &str) -> Option<PreparedPrompt> {
        let sources = self.sources.as_ref()?;
        let Some(previous) = baseline(history) else {
            let module = view
                .modules()
                .map(|(source, m)| Module::new(source, Some(m), None))
                .collect();
            return Some(PreparedPrompt::Full {
                text: xml(Document::Full { cwd, module })?,
                sources: sources.clone(),
            });
        };
        let mut changes = PromptChanges::new();
        for (source, digest) in sources {
            if previous.get(source.as_str()) != Some(digest) {
                changes.insert(source.clone(), Some(*digest));
            }
        }
        for source in previous.keys() {
            if !sources.contains_key(*source) {
                changes.insert((*source).to_owned(), None);
            }
        }
        if changes.is_empty() {
            return None;
        }
        let module = changes
            .iter()
            .map(|(source, digest)| {
                let action = match (digest, previous.contains_key(source.as_str())) {
                    (None, _) => Action::Removed,
                    (Some(_), true) => Action::Modified,
                    (Some(_), false) => Action::Added,
                };
                Module::new(source, view.get(source), Some(action))
            })
            .collect();
        Some(PreparedPrompt::Delta {
            text: xml(Document::Delta { module })?,
            changes,
        })
    }
}

fn baseline(history: &Contexts) -> Option<BTreeMap<&str, [u8; 32]>> {
    let mut latest = BTreeMap::new();
    for entry in history.marked_entries().rev() {
        match &entry.data {
            Kind::Prompt {
                sources: Some(sources),
                ..
            } => {
                for (source, digest) in sources {
                    latest.entry(source.as_str()).or_insert(Some(*digest));
                }
                return Some(
                    latest
                        .into_iter()
                        .filter_map(|(source, digest)| Some((source, digest?)))
                        .collect(),
                );
            }
            Kind::Message {
                updates: Some(updates),
                ..
            } => {
                for (source, digest) in updates {
                    latest.entry(source.as_str()).or_insert(*digest);
                }
            }
            _ => (),
        }
    }
    None
}
