use std::env;
use std::path::{Path, PathBuf};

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

    /// 读取 `WIND_ROOT_DIR`，缺省为 `<用户主目录>/.windai`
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

    /// mod 目录，版本号只记录在 `mod.json` 里，磁盘上没有版本层级
    pub fn mod_root(&self, name: &str) -> PathBuf {
        self.mods_root().join(name)
    }

    pub fn sessions_root(&self) -> PathBuf {
        self.root.join(SESSIONS_DIR)
    }

    pub fn topic_dir(&self, topic: &str) -> PathBuf {
        self.sessions_root().join(topic)
    }

    pub fn session_file(&self, topic: &str, session: &str) -> PathBuf {
        self.topic_dir(topic).join(format!("{session}.jsonl"))
    }
}
