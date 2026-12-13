use super::{Result, TopicError, error::io};
use module::Manifest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use utils::dirs::{AppDirs, atomic_write, canonical_directory};
use utils::name::is_file_component;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicFile {
    version: u32,
    pub id: String,
    pub work_directory: PathBuf,
    pub enabled_mods: BTreeSet<String>,
}

const TOPIC_VERSION: u32 = 2;

pub fn validate_id(id: &str) -> Result<()> {
    if !is_file_component(id) || id.len() + ".jsonl".len() > 255 {
        return Err(TopicError::InvalidId(id.into()));
    }
    Ok(())
}

impl TopicFile {
    pub fn create(
        dirs: &AppDirs,
        id: String,
        work_directory: &Path,
        enabled_mods: BTreeSet<String>,
    ) -> Result<Self> {
        validate_id(&id)?;
        let work_directory =
            canonical_directory(work_directory).map_err(|e| io(work_directory, e))?;
        let root = dirs.sessions_root();
        let dir = dirs.topic_dir(&id);
        let file = Self {
            version: TOPIC_VERSION,
            id,
            work_directory,
            enabled_mods,
        };
        fs::create_dir_all(&root).map_err(|e| io(&root, e))?;
        fs::create_dir(&dir).map_err(|e| io(&dir, e))?;
        if let Err(error) = file.save(dirs) {
            let _ = fs::remove_dir(&dir);
            return Err(error);
        }
        Ok(file)
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        let path = dirs.topic_dir(&self.id).join("meta.json");
        let bytes = serde_json::to_vec_pretty(self).map_err(|source| TopicError::Shape {
            path: path.clone(),
            source,
        })?;
        atomic_write(&path, &bytes).map_err(|e| io(&path, e))
    }

    pub fn open(dirs: &AppDirs, id: &str) -> Result<Self> {
        validate_id(id)?;
        let dir = dirs.topic_dir(id);
        let path = dir.join("meta.json");
        if !fs::symlink_metadata(&dir)
            .map_err(|e| io(&dir, e))?
            .is_dir()
        {
            return Err(io(&dir, ErrorKind::NotADirectory.into()));
        }
        let bytes = fs::read(&path).map_err(|e| io(&path, e))?;
        let file: Self = serde_json::from_slice(&bytes).map_err(|source| TopicError::Shape {
            path: path.clone(),
            source,
        })?;
        if file.version != TOPIC_VERSION
            || file
                .enabled_mods
                .iter()
                .any(|name| !Manifest::valid_name(name))
            || file.id != id
            || !file.work_directory.is_absolute()
        {
            return Err(TopicError::TopicFile {
                path,
                reason: format!(
                    "expected version {TOPIC_VERSION}, valid mod names, matching id and absolute work directory"
                ),
            });
        }
        if canonical_directory(&file.work_directory).map_err(|e| io(&file.work_directory, e))?
            != file.work_directory
        {
            return Err(TopicError::TopicFile {
                path,
                reason: format!(
                    "work directory has changed: {}",
                    file.work_directory.display()
                ),
            });
        }
        Ok(file)
    }
}

pub fn list(dir: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io(dir, e))? {
        let entry = entry.map_err(|e| io(dir, e))?;
        if let Some(name) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_suffix(".jsonl"))
            && validate_id(name).is_ok()
            && entry
                .file_type()
                .map_err(|e| io(&entry.path(), e))?
                .is_file()
        {
            ids.push(name.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

pub fn session_path(dirs: &AppDirs, topic: &str, id: &str) -> Result<PathBuf> {
    validate_id(id)?;
    let path = dirs.session_file(topic, id);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err(io(&path, ErrorKind::InvalidInput.into())),
        Ok(_) => {
            let resolved = fs::canonicalize(&path).map_err(|e| io(&path, e))?;
            if resolved.file_name() != path.file_name() {
                return Err(TopicError::InvalidId(id.into()));
            }
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(io(&path, error)),
        _ => (),
    }
    Ok(path)
}
