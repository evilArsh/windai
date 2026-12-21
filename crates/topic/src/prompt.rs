use super::runtime::RuntimeInfo;
use agent::context::{Contexts, Kind, PromptChanges, PromptSources};
use agent::handler::PreparedPrompt;
use module::{ActiveView, ModId};
use quick_xml::Writer;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{self, Write};
use std::sync::Arc;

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
    path: String,
}

#[derive(Serialize)]
struct Skills<'a> {
    skill: Vec<Skill<'a>>,
}

struct Fragment {
    digest: [u8; 32],
    xml: Vec<u8>,
}

impl Fragment {
    fn new(view: &ActiveView, source: &ModId) -> Result<Self, quick_xml::SeError> {
        let mut writer = Writer::new(Vec::new());
        for prompt in module_prompts::iter(view).filter(|prompt| &prompt.key.mod_id == source) {
            let instruction = Instruction {
                id: &prompt.key.local_id,
                text: &prompt.content,
            };
            writer.write_serializable("instructions", &instruction)?;
        }
        let skills: Vec<_> = module_skills::iter(view)
            .filter(|skill| &skill.key.mod_id == source)
            .collect();
        if !skills.is_empty() {
            let skills = Skills {
                skill: skills
                    .iter()
                    .map(|s| Skill {
                        id: &s.key.local_id,
                        name: &s.key.local_id,
                        description: &s.description,
                        path: s.path.to_string_lossy().into_owned(),
                    })
                    .collect(),
            };
            writer.write_serializable("available_skills", &skills)?;
        }
        let xml = writer.into_inner();
        Ok(Self {
            digest: Sha256::digest(&xml).into(),
            xml,
        })
    }
}

fn xml_error(error: impl Display) {
    log::error!("cannot serialize resource prompt: {error}");
}

fn document(
    root: &str,
    content: impl FnOnce(&mut Writer<Vec<u8>>) -> io::Result<()>,
) -> Option<String> {
    let mut writer = Writer::new(Vec::new());
    writer
        .create_element(root)
        .write_inner_content(content)
        .map_err(xml_error)
        .ok()?;
    String::from_utf8(writer.into_inner())
        .map_err(xml_error)
        .ok()
}

fn write_module(
    writer: &mut Writer<Vec<u8>>,
    source: &str,
    action: Option<&str>,
    fragment: Option<&Fragment>,
) -> io::Result<()> {
    let mut module = writer.create_element("module");
    if let Some(action) = action {
        module = module.with_attribute(("action", action));
    }
    let module = module.with_attribute(("source", source));
    if let Some(fragment) = fragment.filter(|item| !item.xml.is_empty()) {
        module.write_inner_content(|writer| writer.get_mut().write_all(&fragment.xml))?;
    } else {
        module.write_empty()?;
    }
    Ok(())
}

pub struct Resources {
    full: PreparedPrompt,
    fragments: BTreeMap<String, Arc<Fragment>>,
}

impl Resources {
    pub fn new<'a>(
        view: &ActiveView,
        runtime: &RuntimeInfo,
        instructions: impl Iterator<Item = &'a str>,
    ) -> Option<Self> {
        let mut fragments = BTreeMap::new();
        let mut sources = PromptSources::new();
        for (source, _data) in view.modules() {
            let fragment = Arc::new(Fragment::new(view, source).map_err(xml_error).ok()?);
            sources.insert(source.to_string(), fragment.digest);
            fragments.insert(source.to_string(), fragment);
        }
        let text = document("resources", |writer| {
            writer
                .write_serializable("Runtime", runtime)
                .map_err(io::Error::other)?;
            for text in instructions {
                writer
                    .write_serializable("instructions", &text)
                    .map_err(io::Error::other)?;
            }
            for (source, fragment) in &fragments {
                write_module(writer, source.as_str(), None, Some(fragment))?;
            }
            Ok(())
        })?;
        Some(Self {
            full: PreparedPrompt::Full { text, sources },
            fragments,
        })
    }

    pub fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
        let Some(previous) = baseline(history) else {
            return Some(self.full.clone());
        };
        let mut changes = PromptChanges::new();
        for (source, fragment) in &self.fragments {
            if previous.get(source.as_str()) != Some(&fragment.digest) {
                changes.insert(source.clone(), Some(fragment.digest));
            }
        }
        for source in previous.keys() {
            if !self.fragments.contains_key(*source) {
                changes.insert((*source).to_owned(), None);
            }
        }
        if changes.is_empty() {
            return None;
        }
        let text = document("system-reminder", |writer| {
            for source in changes.keys() {
                let fragment = self.fragments.get(source).map(Arc::as_ref);
                let action = match fragment {
                    None => "removed",
                    Some(_) if previous.contains_key(source.as_str()) => "modified",
                    Some(_) => "added",
                };
                write_module(writer, source, Some(action), fragment)?;
            }
            Ok(())
        })?;
        Some(PreparedPrompt::Delta { text, changes })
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
