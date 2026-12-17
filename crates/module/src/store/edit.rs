mod files;
mod rules;
mod secrets;
mod spec;

use self::files::{Candidate, directory, revision};
pub use self::rules::{ModelRule, RulePreview};
use super::{ModInfo, ModuleStore, read_package};
use crate::manifest::{MOD_MANIFEST, Manifest, valid_name};
use crate::{Result, scan};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use utils::name::is_file_component;

/// Files for a Mod installation or update
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModFiles {
    /// Mod name as declared in mod.json
    pub name: String,
    /// Full UTF-8 text keyed by slash-separated paths relative to the Mod root. Keep secret placeholders
    pub files: BTreeMap<String, String>,
    /// Revision from read_mod for updates. Omit for new installations
    #[serde(default)]
    pub revision: Option<String>,
}

impl fmt::Debug for ModFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModFiles")
            .field("name", &self.name)
            .field("paths", &self.files.keys())
            .field("revision", &self.revision)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModPreview {
    pub info: ModInfo,
    pub files: Vec<String>,
    pub models: Vec<String>,
    pub usable_llms: Vec<String>,
}

fn check_name(name: &str) -> Result<()> {
    if !valid_name(name) || !is_file_component(name) {
        return Err(scan::error(Path::new("name"), "invalid mod name"));
    }
    Ok(())
}

impl ModuleStore {
    fn installation(&self, name: &str, existing: bool) -> Result<PathBuf> {
        check_name(name)?;
        let base = self.dirs.mods_root();
        if base.try_exists().map_err(|e| scan::error(&base, e))? {
            directory(&base)?;
        }
        let snapshot = self.snapshot();
        if existing {
            let loaded = snapshot
                .get(name)
                .ok_or_else(|| scan::error(&base, format!("unknown mod {name}")))?;
            let path = &loaded.installation;
            if path.parent() != Some(&base) {
                return Err(scan::error(
                    &base,
                    "the installation must be a direct child of the mods directory",
                ));
            }
            directory(path)?;
            Ok(path.clone())
        } else {
            let path = self.dirs.mod_root(name);
            if snapshot.get(name).is_some() || path.symlink_metadata().is_ok() {
                return Err(scan::error(&path, "mod already exists"));
            }
            Ok(path)
        }
    }

    pub fn read_mod(&self, name: &str) -> Result<ModFiles> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let root = self.installation(name, true)?;
        let mut files = BTreeMap::new();
        let digest = revision(&root, None, |relative, path| {
            files.insert(relative.to_owned(), path.to_owned());
        })?;
        let path = root.join(MOD_MANIFEST);
        let manifest =
            Manifest::parse(&fs::read_to_string(&path).map_err(|e| scan::error(&path, e))?)?;
        if manifest.name != name {
            return Err(scan::error(
                &path,
                "manifest name changed, rescan before editing",
            ));
        }
        let files = files::read(&manifest, files)?;
        Ok(ModFiles {
            name: name.to_owned(),
            files,
            revision: Some(digest),
        })
    }

    pub fn preview_mod(&self, change: &ModFiles) -> Result<ModPreview> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let candidate = self.stage(change)?;
        let loaded = read_package(&candidate.next)?;
        Ok(ModPreview {
            info: loaded.info(),
            files: candidate.changed,
            models: loaded.models.iter().map(|m| m.name.clone()).collect(),
            usable_llms: loaded
                .models
                .iter()
                .filter(|m| m.adapter.is_llm() && !m.api_key.is_empty())
                .map(|m| m.name.clone())
                .collect(),
        })
    }

    pub fn install(&self, change: ModFiles) -> Result<ModInfo> {
        if change.revision.is_some() {
            return Err(scan::error(
                Path::new("revision"),
                "installation requires a new mod",
            ));
        }
        self.commit(change)
    }

    pub fn update(&self, change: ModFiles) -> Result<ModInfo> {
        if change.revision.is_none() {
            return Err(scan::error(
                Path::new("revision"),
                "read the mod before updating",
            ));
        }
        self.commit(change)
    }

    fn stage(&self, change: &ModFiles) -> Result<Candidate> {
        let target = self.installation(&change.name, change.revision.is_some())?;
        Candidate::stage(self.dirs.root(), target, change)
    }

    fn commit(&self, change: ModFiles) -> Result<ModInfo> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let candidate = self.stage(&change)?;
        read_package(&candidate.next)?;
        let loaded = candidate.commit(change.revision.as_deref())?;
        Ok(self.publish_one(loaded, true))
    }
}
