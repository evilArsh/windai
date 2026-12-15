use super::{Result, TopicError, error::io};
use agent::context::{Context, ModelId};
use ai::Content;
use module::valid_name;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use utils::dirs::{AppDirs, atomic_write, canonical_directory};
use utils::name::is_file_component;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicFile {
    version: u32,
    pub id: String,
    pub work_directory: PathBuf,
    pub enabled_mods: BTreeSet<String>,
    pub disabled_models: BTreeSet<ModelId>,
}

const TOPIC_VERSION: u32 = 2;

#[derive(Debug, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub modified_ms: i64,
    pub title: Option<String>,
}

pub fn list_sessions(dir: &Path) -> Result<Vec<SessionInfo>> {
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
            title: session_title(&path),
        });
    }
    sessions.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(sessions)
}

fn session_title(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file.take(64 * 1024));
    for line in reader.split(b'\n').map_while(std::result::Result::ok) {
        let Ok(entry) = serde_json::from_slice::<Context>(&line) else {
            continue;
        };
        if let Some(message) = entry
            .message_data()
            .filter(|m| m.role.is_user() && entry.is_message())
        {
            return message.content.iter().rev().find_map(|item| match item {
                Content::Text { content } => content
                    .lines()
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(|s| s.chars().take(80).collect()),
                _ => None,
            });
        }
    }
    None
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
        if file.version != TOPIC_VERSION
            || file.enabled_mods.iter().any(|name| !valid_name(name))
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
