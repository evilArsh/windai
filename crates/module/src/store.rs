use super::{models, prompt, scan, skills};
use crate::error::Result;
use crate::manifest::MOD_MANIFEST;
use crate::package::Package;
use crate::prompt::PromptMeta;
use crate::skills::SkillsMeta;
use crate::stamp::FileStamp;
use ai::Model;
use mcp::McpDefinition;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, RwLock};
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModInfo {
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub default_enabled: bool,
    pub instructions: usize,
    pub skills: usize,
    pub models: usize,
    pub mcp: usize,
}

#[derive(Debug)]
pub struct Loaded {
    package: Package,
    installation: PathBuf,
    inputs: scan::Inputs,
    pub prompts: Vec<PromptMeta>,
    pub skills: Vec<SkillsMeta>,
    pub models: Vec<Model>,
    pub mcp: Vec<McpDefinition>,
}

impl Loaded {
    fn unchanged(&self) -> bool {
        self.inputs.unchanged()
            && fs::canonicalize(&self.installation).is_ok_and(|root| root == self.package.root)
            && self.package.mcp().is_ok_and(|servers| servers == self.mcp)
    }

    pub fn same_resources(&self, other: &Self) -> bool {
        ptr::eq(self, other)
            || (self.info() == other.info()
                && self
                    .prompts
                    .iter()
                    .zip(&other.prompts)
                    .all(|(a, b)| a.path == b.path && a.id == b.id && a.content == b.content)
                && self
                    .skills
                    .iter()
                    .zip(&other.skills)
                    .all(|(a, b)| a.path == b.path && a.stamp.digest == b.stamp.digest)
                && self.models == other.models
                && self.mcp == other.mcp)
    }

    pub fn default_enabled(&self) -> bool {
        self.package.manifest.default_enabled
    }

    pub fn info(&self) -> ModInfo {
        ModInfo {
            name: self.package.name().to_owned(),
            version: self.package.version(),
            description: self.package.manifest.description.clone(),
            default_enabled: self.default_enabled(),
            instructions: self.prompts.len(),
            skills: self.skills.len(),
            models: self.models.len(),
            mcp: self.mcp.len(),
        }
    }
}

type Catalog = BTreeMap<String, Arc<Loaded>>;

#[derive(Debug, Default)]
pub struct View {
    pub revision: u64,
    catalog: Catalog,
    installed: bool,
}

impl View {
    pub fn selected(&self, enabled: &BTreeSet<String>) -> Self {
        let catalog = enabled
            .iter()
            .filter_map(|source| {
                self.catalog
                    .get(source)
                    .map(|item| (source.clone(), item.clone()))
            })
            .collect();
        Self {
            catalog,
            revision: self.revision,
            installed: self.installed,
        }
    }

    pub fn get(&self, source: &str) -> Option<&Loaded> {
        self.catalog.get(source).map(Arc::as_ref)
    }

    pub fn modules(&self) -> impl Iterator<Item = (&str, &Loaded)> {
        self.catalog
            .iter()
            .map(|(name, loaded)| (name.as_str(), loaded.as_ref()))
    }

    pub fn models(&self) -> impl Iterator<Item = &Model> {
        self.catalog.values().flat_map(|loaded| &loaded.models)
    }

    pub fn mcp(&self) -> impl Iterator<Item = &McpDefinition> {
        self.catalog.values().flat_map(|loaded| &loaded.mcp)
    }

    pub fn server(&self, source: &str, name: &str) -> Option<&McpDefinition> {
        self.catalog
            .get(source)?
            .mcp
            .iter()
            .find(|definition| definition.name == name)
    }
}

#[derive(Debug)]
pub struct ModuleStore {
    dirs: AppDirs,
    view: RwLock<Arc<View>>,
    writer: Mutex<()>,
}

impl ModuleStore {
    pub fn open(dirs: AppDirs) -> Result<Self> {
        let store = Self {
            dirs,
            view: RwLock::default(),
            writer: Mutex::new(()),
        };
        store.rescan()?;
        Ok(store)
    }

    pub fn snapshot(&self) -> Arc<View> {
        self.view.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn revision(&self) -> u64 {
        self.snapshot().revision
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    pub fn list(&self) -> Vec<ModInfo> {
        self.snapshot()
            .catalog
            .values()
            .map(|loaded| loaded.info())
            .collect()
    }

    /// 指定 mod 的全部资源条目，按 mod 名、类别、id 排序
    pub fn resources(&self, mods: &BTreeSet<String>) -> Vec<ResourceEntry> {
        let view = self.snapshot();
        let catalog = &view.catalog;
        let mut entries = Vec::new();
        for (source, loaded) in catalog.iter().filter(|(name, _)| mods.contains(*name)) {
            let version = loaded.package.version();
            for prompt in &loaded.prompts {
                entries.push(ResourceEntry {
                    source: source.clone(),
                    version,
                    kind: ResourceKind::Instructions,
                    id: prompt.id.clone(),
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

    pub fn load(&self, dir: impl AsRef<Path>) -> Result<ModInfo> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.snapshot();
        let path = dir.as_ref();
        let mut inputs = scan::Inputs::default();
        inputs.track(&path.join(MOD_MANIFEST))?;
        let loaded = scan_mod(path, open_package(path)?, inputs)?;
        let info = loaded.info();
        let mut catalog = old.catalog.clone();
        catalog.insert(info.name.clone(), loaded);
        self.publish(&old, catalog, old.installed);
        Ok(info)
    }

    pub fn unload(&self, name: &str) -> Result<()> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.snapshot();
        let mut catalog = old.catalog.clone();
        catalog.remove(name);
        self.publish(&old, catalog, old.installed);
        Ok(())
    }

    pub fn rescan(&self) -> Result<()> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.snapshot();
        let root = self.dirs.mods_root();
        let installed = scan::metadata(&root)?.is_some();
        let mut catalog = Catalog::new();
        let mut declared = BTreeMap::new();
        if installed || old.installed {
            let by_path: BTreeMap<_, _> = old
                .catalog
                .values()
                .map(|item| (&item.installation, item))
                .collect();
            for path in scan::entries(&root)? {
                let mut inputs = scan::Inputs::default();
                if !fs::metadata(&path)
                    .map_err(|e| scan::error(&path, e))?
                    .is_dir()
                    || inputs.track(&path.join(MOD_MANIFEST))?.is_none()
                {
                    continue;
                }
                let previous = by_path.get(&path).copied();
                if let Some(loaded) = previous.filter(|item| item.unchanged()) {
                    let name = loaded.package.name();
                    declare(&mut declared, name, &path)?;
                    catalog.insert(name.to_owned(), loaded.clone());
                    continue;
                }
                let result = match open_package(&path) {
                    Ok(package) => {
                        declare(&mut declared, package.name(), &path)?;
                        scan_mod(&path, package, inputs)
                    }
                    Err(error) => Err(error),
                };
                let loaded = match result {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        log::warn!("cannot load {}: {error}", path.display());
                        let Some(previous) = previous else {
                            continue;
                        };
                        declare(&mut declared, previous.package.name(), &path)?;
                        previous.clone()
                    }
                };
                catalog.insert(loaded.package.name().to_owned(), loaded);
            }
        }
        self.publish(&old, catalog, installed);
        Ok(())
    }

    fn publish(&self, old: &View, catalog: Catalog, installed: bool) {
        let next = Arc::new(View {
            revision: old.revision + 1,
            catalog,
            installed,
        });
        *self.view.write().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

fn declare(declared: &mut BTreeMap<String, PathBuf>, name: &str, path: &Path) -> Result<()> {
    if let Some(other) = declared.insert(name.to_owned(), path.to_owned())
        && other != path
    {
        return Err(scan::error(
            path,
            format!("duplicate mod {name} also declared at {}", other.display()),
        ));
    }
    Ok(())
}

fn open_package(dir: &Path) -> Result<Package> {
    Package::open(dir).map_err(|e| scan::error(&dir.join(MOD_MANIFEST), e))
}

fn scan_mod(dir: &Path, package: Package, mut inputs: scan::Inputs) -> Result<Arc<Loaded>> {
    Ok(Arc::new(Loaded {
        installation: dir.to_path_buf(),
        prompts: prompt::scan(&package.prompts_dir(), &mut inputs)?,
        skills: skills::scan(&package.skills_dir(), &mut inputs)?,
        models: models::scan(&package.models_dir(), package.name(), &mut inputs)?,
        inputs,
        mcp: package.mcp()?,
        package,
    }))
}
