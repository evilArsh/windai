use super::{Result, TopicError, error::io};
use agent::context::ModelId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use utils::dirs::{AppDirs, atomic_write, canonical_directory};
use utils::name::{is_file_component, is_name};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicFile {
    version: u32,
    pub id: String,
    pub work_directory: PathBuf,
    pub enabled_mods: BTreeSet<String>,
    pub disabled_models: BTreeSet<ModelId>,
    #[serde(default)]
    pub config: Map<String, Value>,
}

const TOPIC_VERSION: u32 = 2;

#[derive(Debug, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub modified_ms: i64,
    pub open: bool,
    #[serde(skip)]
    pub path: PathBuf,
}

pub fn list_sessions(dir: &Path, open: &[String]) -> Result<Vec<SessionInfo>> {
    let mut sessions = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io(dir, e))? {
        let entry = entry.map_err(|e| io(dir, e))?;
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".jsonl"))
        else {
            continue;
        };
        if validate_id(id).is_err() {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(io(&path, error)),
        };
        let modified_ms = metadata
            .modified()
            .map_err(|e| io(&path, e))?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        sessions.push(SessionInfo {
            id: id.to_owned(),
            modified_ms: i64::try_from(modified_ms).unwrap_or(i64::MAX),
            open: open.binary_search_by(|name| name.as_str().cmp(id)).is_ok(),
            path,
        });
    }
    sessions.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(sessions)
}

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
            disabled_models: BTreeSet::new(),
            config: Map::new(),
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
        let path = dirs.topic_meta(&self.id);
        let bytes = serde_json::to_vec_pretty(self).map_err(|source| TopicError::Shape {
            path: path.clone(),
            source,
        })?;
        atomic_write(&path, &bytes).map_err(|e| io(&path, e))
    }

    pub fn open(dirs: &AppDirs, id: &str) -> Result<Self> {
        validate_id(id)?;
        let dir = dirs.topic_dir(id);
        let path = dirs.topic_meta(id);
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
        if file.version != TOPIC_VERSION || file.id != id || !file.work_directory.is_absolute() {
            return Err(TopicError::TopicFile {
                path,
                reason: format!(
                    "expected version {TOPIC_VERSION}, matching id and absolute work directory"
                ),
            });
        }
        if file.enabled_mods.iter().any(|name| !is_name(name)) {
            return Err(TopicError::TopicFile {
                path,
                reason: "invalid Mod name".into(),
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
