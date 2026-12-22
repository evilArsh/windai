use crate::{
    Error, MOD_MANIFEST, ModPackage, ModSnapshot, ModuleSnapshot, ResourceDiagnostic,
    ResourceRegistry, Result,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use utils::dirs::AppDirs;
use utils::name::is_name;

const MANIFEST_TYPE: &str = "manifest";

/// Rescans publish a new snapshot without invalidating existing readers
pub struct ModuleStore {
    dirs: AppDirs,
    registry: ResourceRegistry,
    snapshot: RwLock<Arc<ModuleSnapshot>>,
    writer: Mutex<()>,
}

impl ModuleStore {
    pub fn open(dirs: AppDirs, registry: ResourceRegistry) -> Result<Self> {
        let store = Self {
            dirs,
            registry,
            snapshot: RwLock::new(Arc::new(ModuleSnapshot::default())),
            writer: Mutex::new(()),
        };
        store.rescan()?;
        Ok(store)
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    pub fn registry(&self) -> &ResourceRegistry {
        &self.registry
    }

    pub(crate) fn lock_writer(&self) -> std::sync::MutexGuard<'_, ()> {
        self.writer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn snapshot(&self) -> Arc<ModuleSnapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn list(&self) -> Vec<ModPackage> {
        self.snapshot()
            .modules()
            .map(|(_, module)| module.package().clone())
            .collect()
    }

    pub fn diagnostics(&self) -> Vec<crate::ResourceDiagnostic> {
        self.snapshot().diagnostics().to_vec()
    }

    pub fn rescan(&self) -> Result<()> {
        let _guard = self.lock_writer();
        let (modules, diagnostics) = self.discover_modules()?;
        self.publish(modules, diagnostics);
        Ok(())
    }

    /// Packages outside the Mods directory can shadow an installed Mod with the same name
    pub fn load(&self, path: impl AsRef<Path>) -> Result<ModPackage> {
        let _guard = self.lock_writer();
        let package = Self::open_package(path.as_ref())?;
        let loaded = self.load_package(package.clone());
        let current = self.snapshot();
        let mut modules = current
            .modules()
            .map(|(name, module)| (name.clone(), module.clone()))
            .collect::<BTreeMap<_, _>>();
        modules.insert(package.name().to_owned(), loaded);
        let diagnostics = current
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.mod_name != package.name())
            .cloned()
            .collect();
        self.publish(modules, diagnostics);
        Ok(package)
    }

    /// Unloading an unknown name succeeds
    pub fn unload(&self, name: &str) -> Result<()> {
        let _guard = self.lock_writer();
        let current = self.snapshot();
        let mut modules = current
            .modules()
            .map(|(key, module)| (key.clone(), module.clone()))
            .collect::<BTreeMap<_, _>>();
        modules.remove(name);
        let diagnostics = current
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.mod_name != name)
            .cloned()
            .collect();
        self.publish(modules, diagnostics);
        Ok(())
    }

    pub(crate) fn discover_modules(
        &self,
    ) -> Result<(BTreeMap<String, ModSnapshot>, Vec<ResourceDiagnostic>)> {
        let root = self.dirs.mods_root();
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok((BTreeMap::new(), Vec::new()));
            }
            Err(source) => return Err(Error::Io { path: root, source }),
        };

        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| Error::Io {
                path: root.clone(),
                source,
            })?;
            let path = entry.path();
            if entry
                .file_type()
                .map_err(|source| Error::Io {
                    path: path.clone(),
                    source,
                })?
                .is_dir()
            {
                paths.push(path);
            }
        }
        paths.sort();

        let mut modules = BTreeMap::new();
        let mut diagnostics = Vec::new();
        for path in paths {
            let package = match ModPackage::open(&path) {
                Ok(package) => package,
                Err(error) => {
                    diagnostics.push(Self::manifest_diagnostic(&path, error));
                    continue;
                }
            };
            let Some(package) = package else {
                continue;
            };
            let name = package.name().to_owned();
            if modules.contains_key(&name) {
                diagnostics.push(ResourceDiagnostic::new(
                    name,
                    MANIFEST_TYPE,
                    path.join(MOD_MANIFEST),
                    "duplicate Mod name, retaining the first package",
                ));
                continue;
            }
            let module = self.load_package(package);
            modules.insert(name, module);
        }
        Ok((modules, diagnostics))
    }

    fn manifest_diagnostic(path: &Path, error: Error) -> ResourceDiagnostic {
        let mod_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| is_name(name))
            .unwrap_or("manifest");
        ResourceDiagnostic::new(
            mod_name,
            MANIFEST_TYPE,
            path.join(MOD_MANIFEST),
            format!("invalid manifest: {error}"),
        )
    }

    fn open_package(path: &Path) -> Result<ModPackage> {
        ModPackage::open(path)?
            .ok_or_else(|| Error::Manifest(format!("missing {MOD_MANIFEST} in {}", path.display())))
    }

    fn load_package(&self, package: ModPackage) -> ModSnapshot {
        let resources = self
            .registry
            .iter()
            .map(|provider| {
                let resource_type = provider.resource_type().to_owned();
                (resource_type, provider.load(&package))
            })
            .collect();
        ModSnapshot::new(package, resources)
    }

    pub(crate) fn publish(
        &self,
        modules: BTreeMap<String, ModSnapshot>,
        diagnostics: Vec<ResourceDiagnostic>,
    ) {
        let next = Arc::new(ModuleSnapshot::new(modules, diagnostics));
        *self
            .snapshot
            .write()
            .unwrap_or_else(|error| error.into_inner()) = next;
    }
}
