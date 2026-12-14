use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const TOPIC_META_FILE: &str = "meta.json";
const MODS_DIR: &str = "mods";
const SESSIONS_DIR: &str = "sessions";
const FALLBACK_ROOT: &str = ".windai";
const ROOT_ENV: &str = "WIND_ROOT_DIR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    root: PathBuf,
}

impl AppDirs {
    pub fn under(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn resolve() -> Self {
        Self::select(env::var(ROOT_ENV).ok(), env::home_dir())
    }

    fn select(root: Option<String>, home: Option<PathBuf>) -> Self {
        match root.filter(|value| !value.is_empty()) {
            Some(value) => Self::under(value),
            None => match home {
                Some(home) => Self::under(home.join(FALLBACK_ROOT)),
                None => Self::under(FALLBACK_ROOT),
            },
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn mods_root(&self) -> PathBuf {
        self.root.join(MODS_DIR)
    }

    pub fn mod_root(&self, name: &str) -> PathBuf {
        self.mods_root().join(name)
    }

    pub fn sessions_root(&self) -> PathBuf {
        self.root.join(SESSIONS_DIR)
    }

    pub fn topic_dir(&self, topic: &str) -> PathBuf {
        self.sessions_root().join(topic)
    }

    pub fn topic_meta(&self, topic: &str) -> PathBuf {
        self.topic_dir(topic).join(TOPIC_META_FILE)
    }

    pub fn session_file(&self, topic: &str, session: &str) -> PathBuf {
        self.topic_dir(topic).join(format!("{session}.jsonl"))
    }
}

pub fn canonical_directory(path: &Path) -> io::Result<PathBuf> {
    let absolute = fs::canonicalize(path)?;
    if !fs::metadata(&absolute)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(absolute)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
