mod edit;

use super::error::{ModError, Result};
use super::manifest::MOD_MANIFEST;
use super::package::Package;
use super::prompt::PromptMeta;
use super::skills::SkillsMeta;
use super::{models, prompt, scan, skills};
use ai::Model;
pub use edit::{ModFiles, ModPreview, ModelRule, RulePreview};
use mcp::McpDefinition;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use utils::dirs::AppDirs;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModInfo {
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub default_enabled: bool,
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

    pub fn default_enabled(&self) -> bool {
        self.package.manifest.default_enabled
    }

    pub fn info(&self) -> ModInfo {
        ModInfo {
            name: self.package.name().to_owned(),
            version: self.package.manifest.version,
            description: self.package.manifest.description.clone(),
            default_enabled: self.default_enabled(),
        }
    }
}

type Catalog = BTreeMap<String, Arc<Loaded>>;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModDiagnostic {
    pub path: String,
    pub reason: String,
    pub retained_previous: bool,
}

impl ModDiagnostic {
    fn new(dir: &Path, error: &ModError, retained_previous: bool) -> Self {
        let (file, reason) = match error {
            ModError::Rule { path, .. } => (Path::new(path), "invalid model rule"),
            ModError::Resource { path, .. } => {
                let path = Path::new(path);
                let reason = match path.file_name().and_then(|s| s.to_str()) {
                    Some(MOD_MANIFEST) => "invalid mod manifest",
                    Some("SKILL.md") => "invalid skill document",
                    _ if path
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("json")) =>
                    {
                        "invalid provider file"
                    }
                    _ => "unreadable or invalid resource",
                };
                (path, reason)
            }
            _ => (dir, "invalid mod manifest"),
        };
        let canonical = fs::canonicalize(dir).ok();
        let relative = file
            .strip_prefix(dir)
            .ok()
            .or_else(|| file.strip_prefix(canonical.as_ref()?).ok());
        let mut path = PathBuf::from(dir.file_name().unwrap_or_default());
        if let Some(relative) = relative {
            path.push(relative);
        }
        Self {
            path: path.to_string_lossy().replace('\\', "/"),
            reason: reason.into(),
            retained_previous,
        }
    }
}

#[derive(Debug, Default)]
pub struct View {
    catalog: Catalog,
    installed: bool,
    diagnostics: Vec<ModDiagnostic>,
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
            installed: self.installed,
            diagnostics: self.diagnostics.clone(),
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

    pub fn diagnostics(&self) -> Vec<ModDiagnostic> {
        self.snapshot().diagnostics.clone()
    }

    pub fn load(&self, dir: impl AsRef<Path>) -> Result<ModInfo> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let loaded = read_package(dir.as_ref())?;
        Ok(self.publish_one(loaded, self.snapshot().installed))
    }

    fn publish_one(&self, loaded: Arc<Loaded>, installed: bool) -> ModInfo {
        let old = self.snapshot();
        let info = loaded.info();
        let mut diagnostics = old.diagnostics.clone();
        let root = self.dirs.mods_root();
        diagnostics.retain(|issue| !root.join(&issue.path).starts_with(&loaded.installation));
        let mut catalog = old.catalog.clone();
        catalog.insert(info.name.clone(), loaded);
        self.publish(catalog, installed, diagnostics);
        info
    }

    pub fn unload(&self, name: &str) -> Result<()> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.snapshot();
        let mut catalog = old.catalog.clone();
        catalog.remove(name);
        self.publish(catalog, old.installed, old.diagnostics.clone());
        Ok(())
    }

    pub fn rescan(&self) -> Result<()> {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.snapshot();
        let root = self.dirs.mods_root();
        let installed = scan::metadata(&root)?.is_some();
        let mut catalog = Catalog::new();
        let mut diagnostics = Vec::new();
        let mut declared = BTreeMap::new();
        if installed || old.installed {
            let by_path: BTreeMap<_, _> = old
                .catalog
                .values()
                .map(|item| (&item.installation, item))
                .collect();
            for path in scan::entries(&root)? {
                let previous = by_path.get(&path).copied();
                if let Some(loaded) = previous.filter(|item| item.unchanged()) {
                    let name = loaded.package.name();
                    declare(&mut declared, name, &path)?;
                    catalog.insert(name.to_owned(), loaded.clone());
                    continue;
                }
                let mut inputs = scan::Inputs::default();
                if !fs::metadata(&path)
                    .map_err(|e| scan::error(&path, e))?
                    .is_dir()
                {
                    continue;
                }
                let result = match Package::open(&path, &mut inputs) {
                    Ok(None) => continue,
                    Ok(Some(package)) => {
                        declare(&mut declared, package.name(), &path)?;
                        scan_mod(&path, package, inputs)
                    }
                    Err(error) => Err(error),
                };
                let loaded = match result {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        let issue = ModDiagnostic::new(&path, &error, previous.is_some());
                        log::warn!("cannot load {}: {}", issue.path, issue.reason);
                        diagnostics.push(issue);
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
        self.publish(catalog, installed, diagnostics);
        Ok(())
    }

    fn publish(&self, catalog: Catalog, installed: bool, diagnostics: Vec<ModDiagnostic>) {
        let next = Arc::new(View {
            catalog,
            installed,
            diagnostics,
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

fn read_package(path: &Path) -> Result<Arc<Loaded>> {
    let mut inputs = scan::Inputs::default();
    let package = Package::open(path, &mut inputs)?
        .ok_or_else(|| scan::error(&path.join(MOD_MANIFEST), "missing manifest"))?;
    scan_mod(path, package, inputs)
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
