use module::ModuleStore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use utils::dirs::AppDirs;

#[derive(Debug, Serialize, Deserialize)]
struct TopicFile {
    version: u32,
    id: String,
    work_directory: PathBuf,
    mods: BTreeSet<String>,
}

pub struct TopicState {
    id: String,
    work_directory: PathBuf,
    dirs: AppDirs,
    mods: RwLock<BTreeSet<String>>,
    mods_version: AtomicU64,
    path: PathBuf,
}

impl TopicState {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn work_directory(&self) -> &Path {
        &self.work_directory
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    pub fn mods(&self) -> BTreeSet<String> {
        self.mods
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn mods_version(&self) -> u64 {
        self.mods_version.load(Ordering::Acquire)
    }
}

pub struct Topic {
    store: Arc<ModuleStore>,
    state: Arc<TopicState>,
}

impl Topic {}
