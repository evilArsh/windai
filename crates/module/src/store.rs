//! todo

use crate::error::{ModError, Result};
use crate::manifest::MOD_MANIFEST;
use crate::package::Package;
use crate::prompt::PromptMeta;
use crate::skills::SkillsMeta;
use crate::stamp::FileStamp;
use ai::Model;
use mcp::McpDefinition;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use utils::dirs::AppDirs;

/// 资源条目的类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Instructions,
    Skill,
}

/// 可被注入模型的资源条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceEntry {
    /// mod 名
    pub source: String,
    /// mod 在清单中声明的版本
    pub version: u32,
    pub kind: ResourceKind,
    /// 指令为含扩展名的文件名，技能为 frontmatter 的 name
    pub id: String,
    /// 规范化的绝对路径
    pub path: String,
    pub stamp: FileStamp,
}

/// 目录册中的一项，供上层展示
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModInfo {
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub instructions: usize,
    pub skills: usize,
    pub models: usize,
    pub mcp: usize,
}

#[derive(Debug)]
struct Loaded {
    package: Package,
    prompts: Vec<PromptMeta>,
    skills: Vec<SkillsMeta>,
    models: Vec<Model>,
    mcp: Vec<McpDefinition>,
}

impl Loaded {
    fn info(&self) -> ModInfo {
        ModInfo {
            name: self.package.name().to_owned(),
            version: self.package.version(),
            description: self.package.manifest.description.clone(),
            instructions: self.prompts.len(),
            skills: self.skills.len(),
            models: self.models.len(),
            mcp: self.mcp.len(),
        }
    }
}

/// 进程内全局的 mod 管理器
///
/// 目录册以 `mods_root` 为唯一权威来源：`rescan` 用扫描结果整体替换它，因此由
/// [`ModuleStore::load`] 从 `mods_root` 之外临时装载的 mod 会在下一次 `rescan` 消失；
/// 目录位于 `mods_root` 之下的 mod 自然被保留。
#[derive(Debug)]
pub struct ModuleStore {
    dirs: AppDirs,
    /// 与目录册同一临界区更新的单调计数，读它不需要加锁
    revision: AtomicU64,
    catalog: RwLock<BTreeMap<String, Arc<Loaded>>>,
}

impl ModuleStore {
    /// 打开一个以 `mods_root` 为来源的目录册，坏 mod 被跳过并记 warn
    pub fn open(dirs: AppDirs) -> Result<Self> {
        let store = Self {
            dirs,
            revision: AtomicU64::new(0),
            catalog: RwLock::new(BTreeMap::new()),
        };
        store.rescan()?;
        Ok(store)
    }

    /// 目录册可能变化的计数；相等即表示自上次读取以来没有任何装载或改动
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    pub fn list(&self) -> Vec<ModInfo> {
        self.read().values().map(|loaded| loaded.info()).collect()
    }

    /// 指定 mod 的全部资源条目，按 mod 名、类别、id 排序
    pub fn resources(&self, mods: &BTreeSet<String>) -> Vec<ResourceEntry> {
        let catalog = self.read();
        let mut entries = Vec::new();
        for (source, loaded) in catalog.iter().filter(|(name, _)| mods.contains(*name)) {
            let version = loaded.package.version();
            for prompt in &loaded.prompts {
                entries.push(ResourceEntry {
                    source: source.clone(),
                    version,
                    kind: ResourceKind::Instructions,
                    id: file_name(&prompt.path),
                    path: prompt.path.clone(),
                    stamp: prompt.stamp.clone(),
                });
            }
            for skill in &loaded.skills {
                entries.push(ResourceEntry {
                    source: source.clone(),
                    version,
                    kind: ResourceKind::Skill,
                    id: skill.name.clone(),
                    path: skill.path.clone(),
                    stamp: skill.stamp.clone(),
                });
            }
        }
        entries
    }

    pub fn prompts(&self, mods: &BTreeSet<String>) -> Vec<(String, PromptMeta)> {
        let catalog = self.read();
        catalog
            .iter()
            .filter(|(name, _)| mods.contains(*name))
            .flat_map(|(source, loaded)| {
                loaded
                    .prompts
                    .iter()
                    .map(move |prompt| (source.clone(), prompt.clone()))
            })
            .collect()
    }

    pub fn skills(&self, mods: &BTreeSet<String>) -> Vec<(String, SkillsMeta)> {
        let catalog = self.read();
        catalog
            .iter()
            .filter(|(name, _)| mods.contains(*name))
            .flat_map(|(source, loaded)| {
                loaded
                    .skills
                    .iter()
                    .map(move |skill| (source.clone(), skill.clone()))
            })
            .collect()
    }

    /// 跨 mod 重名的模型只保留目录序中的第一个
    pub fn models(&self, mods: &BTreeSet<String>) -> Vec<Model> {
        let catalog = self.read();
        let mut seen = BTreeSet::new();
        catalog
            .iter()
            .filter(|(name, _)| mods.contains(*name))
            .flat_map(|(_, loaded)| loaded.models.iter().cloned())
            .filter(|model| seen.insert(model.name.clone()))
            .collect()
    }

    pub fn mcp(&self, mods: &BTreeSet<String>) -> Vec<McpDefinition> {
        let catalog = self.read();
        catalog
            .iter()
            .filter(|(name, _)| mods.contains(*name))
            .flat_map(|(_, loaded)| loaded.mcp.iter().cloned())
            .collect()
    }

    /// 装载任意目录中的 mod，同名覆盖；不去校验它是否位于 `mods_root` 之下
    pub fn load(&self, dir: impl AsRef<Path>) -> Result<ModInfo> {
        let loaded = Arc::new(scan_mod(dir.as_ref())?);
        let info = loaded.info();
        let mut catalog = self.write();
        catalog.insert(info.name.clone(), loaded);
        self.revision.fetch_add(1, Ordering::Release);
        Ok(info)
    }

    /// 从目录册移除一个 mod；名字不存在时也返回成功
    pub fn unload(&self, name: &str) -> Result<()> {
        let mut catalog = self.write();
        catalog.remove(name);
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// 重新扫描 `mods_root` 并整体替换目录册
    pub fn rescan(&self) -> Result<()> {
        let mods = self.scan_root()?;
        let mut catalog = self.write();
        *catalog = mods;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// 扫描在锁外完成，避免持锁做磁盘 I/O
    fn scan_root(&self) -> Result<BTreeMap<String, Arc<Loaded>>> {
        let root = self.dirs.mods_root();
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => {
                return Err(ModError::Resource {
                    path: root.display().to_string(),
                    reason: error.to_string(),
                });
            }
        };

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.join(MOD_MANIFEST).is_file())
            .collect();
        dirs.sort();

        let mut mods = BTreeMap::new();
        for dir in dirs {
            match scan_mod(&dir) {
                Ok(loaded) => {
                    let loaded = Arc::new(loaded);
                    mods.insert(loaded.package.name().to_owned(), loaded);
                }
                Err(error) => log::warn!("cannot load the mod at {}: {error}", dir.display()),
            }
        }
        Ok(mods)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, Arc<Loaded>>> {
        self.catalog
            .read()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, Arc<Loaded>>> {
        self.catalog
            .write()
            .unwrap_or_else(|error| error.into_inner())
    }
}

fn scan_mod(dir: &Path) -> Result<Loaded> {
    let package = Package::open(dir)?;
    let prompts = package.prompts();
    let skills = package.skills();
    let models = package.models();
    let mcp = package.mcp()?;
    Ok(Loaded {
        package,
        prompts,
        skills,
        models,
        mcp,
    })
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}
