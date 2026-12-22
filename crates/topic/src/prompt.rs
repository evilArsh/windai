use super::runtime::RuntimeInfo;
use agent::context::{Contexts, Kind, PromptChanges, PromptSources};
use agent::handler::PreparedPrompt;
use module::{ActiveView, ModSnapshot};
use quick_xml::Writer;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io::{self, Write};
use std::sync::Arc;

struct Fragment {
    digest: [u8; 32],
    xml: Vec<u8>,
}

impl Fragment {
    fn new(module: &ModSnapshot) -> Self {
        let mut writer = Writer::new(Vec::new());
        for (kind, catalog) in module.catalogs() {
            let offset = writer.get_ref().len();
            if catalog.write_prompt(&mut writer).is_err() {
                writer.get_mut().truncate(offset);
                log::error!(
                    "cannot serialize {kind} prompt for Mod {}",
                    module.package().name()
                );
            }
        }
        let xml = writer.into_inner();
        Self {
            digest: Sha256::digest(&xml).into(),
            xml,
        }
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
        previous: Option<(&Self, &BTreeSet<String>)>,
    ) -> Option<Self> {
        let mut fragments = BTreeMap::new();
        let mut sources = PromptSources::new();
        for (source, data) in view.modules() {
            let cached = previous
                .filter(|(_, changed)| !changed.contains(source))
                .and_then(|(resources, _)| resources.fragments.get(source));
            let fragment = match cached {
                Some(fragment) => fragment.clone(),
                None => Arc::new(Fragment::new(data)),
            };
            sources.insert(source.clone(), fragment.digest);
            fragments.insert(source.clone(), fragment);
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
                write_module(writer, source, None, Some(fragment))?;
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

#[cfg(test)]
mod tests {
    use super::{Arc, Resources, RuntimeInfo};
    use crate::storage::TopicFile;
    use module::{MOD_MANIFEST, ModuleStore};
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;
    use utils::dirs::AppDirs;

    #[test]
    fn rescan_reuses_fragments_for_unchanged_mods() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::under(tmp.path());
        let ids = ["first", "second"];
        for id in ids {
            let root = dirs.mod_root(id);
            fs::create_dir_all(root.join("prompts")).unwrap();
            fs::write(
                root.join(MOD_MANIFEST),
                json!({
                    "name":id, "version":"1", "default_enabled": true
                })
                .to_string(),
            )
            .unwrap();
            fs::write(root.join("prompts/style.md"), id).unwrap();
        }
        let selected = ids.map(str::to_owned).into();
        let file = TopicFile::create(&dirs, "work".into(), tmp.path(), selected).unwrap();
        let runtime = RuntimeInfo::new(&dirs, &file);
        let store = ModuleStore::open(dirs.clone(), module_builtin::registry()).unwrap();
        let original = store.snapshot();
        let first = Resources::new(
            &original.active(&file.enabled_mods),
            &runtime,
            std::iter::empty(),
            None,
        )
        .unwrap();

        fs::write(dirs.mod_root("first").join("prompts/style.md"), "updated").unwrap();
        store.rescan().unwrap();
        let changed = store.snapshot();
        let second = Resources::new(
            &changed.active(&file.enabled_mods),
            &runtime,
            std::iter::empty(),
            Some((&first, &changed.changed_modules(&original))),
        )
        .unwrap();
        assert!(Arc::ptr_eq(
            &first.fragments["second"],
            &second.fragments["second"]
        ));
        assert_ne!(
            first.fragments["first"].digest,
            second.fragments["first"].digest
        );
        let xml = std::str::from_utf8(&second.fragments["first"].xml).unwrap();
        assert!(xml.contains("updated") && !xml.contains("second"));

        let skill = dirs.mod_root("second").join("skills/review");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join(module_skills::SKILL_FILE),
            "---\nname: review\ndescription: Check changes\n---\n",
        )
        .unwrap();
        store.rescan().unwrap();
        let updated = store.snapshot();
        let third = Resources::new(
            &updated.active(&file.enabled_mods),
            &runtime,
            std::iter::empty(),
            Some((&second, &updated.changed_modules(&changed))),
        )
        .unwrap();
        assert!(Arc::ptr_eq(
            &second.fragments["first"],
            &third.fragments["first"]
        ));
        let xml = std::str::from_utf8(&third.fragments["second"].xml).unwrap();
        assert!(xml.contains(r#"<skill id="review">"#));
        assert!(!xml.contains("<name>"));
    }
}
