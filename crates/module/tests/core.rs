use module::{
    Manifest, ModPackage, ModSnapshot, ModuleSnapshot, ResourceDescriptor, ResourceDiagnostic,
    ResourceKey, ResourceProvider, ResourceRegistry, ResourceSnapshot, ResourceStatus,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;
use tempfile::tempdir;
use utils::dirs::AppDirs;

struct TestProvider {
    kind: &'static str,
    root: &'static str,
    load: ResourceSnapshot,
}

impl ResourceProvider for TestProvider {
    fn resource_type(&self) -> &str {
        self.kind
    }

    fn default_root(&self) -> &'static str {
        self.root
    }

    fn load(&self, _package: &ModPackage) -> ResourceSnapshot {
        self.load.clone()
    }
}
#[test]
fn manifest_public_fields() {
    let m = Manifest::parse(
        r#"{"name":"demo","version":"1","default_enabled":true,"description":"x"}"#,
    )
    .unwrap();
    assert!(m.default_enabled);
    assert_eq!(m.name, "demo");
}
#[test]
fn unknown_field_rejected() {
    assert!(
        Manifest::parse(r#"{"name":"demo","version":"1","default_enabled":true,"models":{}}"#)
            .is_err()
    );
}
#[test]
fn package_missing_manifest() {
    let d = tempdir().unwrap();
    assert!(ModPackage::open(d.path()).unwrap().is_none());
}
#[test]
fn package_and_safe_root() {
    let d = tempdir().unwrap();
    fs::write(
        d.path().join("mod.json"),
        r#"{"name":"demo","version":"1","default_enabled":false}"#,
    )
    .unwrap();
    let p = ModPackage::open(d.path()).unwrap().unwrap();
    let root = d.path().canonicalize().unwrap();
    assert_eq!(p.name(), "demo");
    assert_eq!(p.resource_dir("models"), root.join("models"));
    assert_eq!(p.resource_dir("../outside"), root);
    assert_eq!(p.resource_dir("/outside"), root);
    assert!(p.read_file("../x").is_err());
}
#[test]
fn invalid_name_rejected() {
    for name in ["bad/name", ".", "..", ""] {
        let manifest = format!(r#"{{"name":"{name}","version":"1","default_enabled":true}}"#);
        assert!(
            serde_json::from_str::<Manifest>(&manifest).is_err(),
            "{name} must be rejected"
        );
    }
}

#[test]
fn registry_rejects_invalid_types_and_duplicate_types_or_roots() {
    let mut registry = ResourceRegistry::new();
    let invalid = Arc::new(TestProvider {
        kind: "bad/type",
        root: "skills",
        load: ResourceSnapshot::absent(),
    });
    assert!(matches!(
        registry.register(invalid),
        Err(module::Error::InvalidResourceType(_))
    ));
    let first = Arc::new(TestProvider {
        kind: "skills",
        root: "skills",
        load: ResourceSnapshot::absent(),
    });
    registry.register(first).unwrap();
    let duplicate_type = Arc::new(TestProvider {
        kind: "skills",
        root: "other",
        load: ResourceSnapshot::absent(),
    });
    assert!(registry.register(duplicate_type).is_err());
    let duplicate_root = Arc::new(TestProvider {
        kind: "other",
        root: "skills",
        load: ResourceSnapshot::absent(),
    });
    assert!(registry.register(duplicate_root).is_err());
    assert_eq!(registry.iter().count(), 1);
    assert_eq!(registry.get("skills").unwrap().default_root(), "skills");
}

#[test]
fn registry_exposes_registered_resource_conventions() {
    let mut registry = ResourceRegistry::new();
    registry
        .register(Arc::new(TestProvider {
            kind: "models",
            root: "models",
            load: ResourceSnapshot::absent(),
        }))
        .unwrap();
    registry
        .register(Arc::new(TestProvider {
            kind: "assets",
            root: "assets",
            load: ResourceSnapshot::absent(),
        }))
        .unwrap();

    assert_eq!(
        registry
            .iter()
            .map(|p| (p.resource_type(), p.default_root()))
            .collect::<Vec<_>>(),
        [("models", "models"), ("assets", "assets")]
    );
}

struct TestCatalog;

impl module::ResourceCatalog for TestCatalog {}

#[test]
fn active_view_filters_slots_and_downcasts_catalogs() {
    let mod_name = "demo".to_owned();
    let kind = "skills";
    let key = ResourceKey::new(mod_name.clone(), kind, "one").unwrap();
    let descriptor = ResourceDescriptor::new(key, "One", None);
    let diagnostic = ResourceDiagnostic::new(
        mod_name.clone(),
        "models",
        "models/catalog.json",
        "invalid catalog",
    );
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(module::MOD_MANIFEST),
        r#"{"name":"demo","version":"1","default_enabled":true}"#,
    )
    .unwrap();
    let package = ModPackage::open(dir.path()).unwrap().unwrap();
    let mut resources = BTreeMap::new();
    resources.insert(
        kind.to_owned(),
        ResourceSnapshot::loaded(
            Some("revision".into()),
            vec![descriptor],
            Some(Arc::new(TestCatalog)),
        ),
    );
    resources.insert(
        "models".into(),
        ResourceSnapshot::failed(vec![diagnostic.clone()]),
    );
    let absent_kind = "prompts";
    resources.insert(absent_kind.to_owned(), ResourceSnapshot::absent());
    let mut modules = BTreeMap::new();
    modules.insert(mod_name.clone(), ModSnapshot::new(package, resources));
    let snapshot = ModuleSnapshot::new(modules, vec![diagnostic]);

    let mut selected = BTreeSet::new();
    selected.insert(mod_name.clone());
    let active = snapshot.active(&selected);
    assert!(std::ptr::eq(
        snapshot.module(&mod_name).unwrap(),
        active.module(&mod_name).unwrap()
    ));
    assert!(active.catalog::<TestCatalog>(&mod_name, kind).is_some());
    assert!(active.catalog::<String>(&mod_name, kind).is_none());
    assert_eq!(
        active.status(&mod_name, "models"),
        Some(ResourceStatus::Failed)
    );
    assert!(active.catalog::<TestCatalog>(&mod_name, "models").is_none());
    assert!(
        active
            .catalog::<TestCatalog>(&mod_name, absent_kind)
            .is_none()
    );
    assert_eq!(active.descriptors().count(), 1);
    assert_eq!(snapshot.diagnostics().len(), 1);

    selected.clear();
    let empty = snapshot.active(&selected);
    assert!(empty.module(&mod_name).is_none());
    assert!(active.module(&mod_name).is_some());
    assert!(empty.catalog::<TestCatalog>(&mod_name, kind).is_none());
    assert_eq!(snapshot.modules().count(), 1);
}

struct DirectoryProvider {
    kind: &'static str,
    root: &'static str,
}

impl ResourceProvider for DirectoryProvider {
    fn resource_type(&self) -> &str {
        self.kind
    }

    fn default_root(&self) -> &'static str {
        self.root
    }

    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let root = package.resource_dir(self.root);
        if !root.exists() {
            return ResourceSnapshot::absent();
        }
        if root.join("invalid").exists() {
            return ResourceSnapshot::failed(vec![ResourceDiagnostic::new(
                package.name(),
                self.kind,
                root.join("invalid"),
                "invalid resource",
            )]);
        }
        ResourceSnapshot::loaded(
            fs::read_dir(root)
                .ok()
                .map(|entries| entries.count().to_string()),
            Vec::new(),
            None,
        )
    }
}

#[test]
fn store_isolates_provider_failures_and_publishes_immutable_rescans() {
    let temp = tempdir().unwrap();
    let mod_root = temp.path().join("mods").join("demo");
    fs::create_dir_all(mod_root.join("models")).unwrap();
    fs::create_dir_all(mod_root.join("skills")).unwrap();
    fs::write(
        mod_root.join("mod.json"),
        r#"{"name":"demo","version":"1","default_enabled":true}"#,
    )
    .unwrap();
    fs::write(mod_root.join("skills").join("invalid"), "bad").unwrap();

    let mut registry = ResourceRegistry::new();
    registry
        .register(Arc::new(DirectoryProvider {
            kind: "models",
            root: "models",
        }))
        .unwrap();
    registry
        .register(Arc::new(DirectoryProvider {
            kind: "skills",
            root: "skills",
        }))
        .unwrap();

    let store = module::ModuleStore::open(AppDirs::under(temp.path()), registry).unwrap();
    let id = "demo".to_owned();
    let models = "models";
    let skills = "skills";
    let old = store.snapshot();
    assert_eq!(old.status(&id, models), Some(ResourceStatus::Loaded));
    assert_eq!(old.status(&id, skills), Some(ResourceStatus::Failed));
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.diagnostics().len(), 1);
    store.rescan().unwrap();
    assert!(store.snapshot().changed_modules(&old).is_empty());

    fs::remove_file(mod_root.join("skills").join("invalid")).unwrap();
    store.rescan().unwrap();
    assert_eq!(old.status(&id, skills), Some(ResourceStatus::Failed));
    let repaired = store.snapshot();
    assert_eq!(repaired.status(&id, skills), Some(ResourceStatus::Loaded));
    assert_eq!(repaired.changed_modules(&old), [id.clone()].into());

    fs::remove_dir_all(mod_root.join("models")).unwrap();
    store.rescan().unwrap();
    assert_eq!(
        store.snapshot().status(&id, models),
        Some(ResourceStatus::Absent)
    );

    let external = temp.path().join("external");
    fs::create_dir_all(&external).unwrap();
    fs::write(
        external.join("mod.json"),
        r#"{"name":"external","version":"1","default_enabled":false}"#,
    )
    .unwrap();
    let before = store.snapshot();
    let loaded = store.load(&external).unwrap();
    let after = store.snapshot();
    assert_eq!(loaded.name(), "external");
    assert_eq!(
        after.changed_modules(&before),
        [loaded.name().to_owned()].into()
    );
    assert_eq!(store.list().len(), 2);
    store.unload(loaded.name()).unwrap();
    assert_eq!(
        store.snapshot().changed_modules(&after),
        [loaded.name().to_owned()].into()
    );
    assert_eq!(store.list().len(), 1);
}

#[test]
fn store_skips_invalid_manifest_and_continues_discovery() {
    let temp = tempdir().unwrap();
    let mods = temp.path().join("mods");
    let broken = mods.join("broken");
    let valid = mods.join("valid");
    fs::create_dir_all(&broken).unwrap();
    fs::create_dir_all(&valid).unwrap();
    fs::write(broken.join(module::MOD_MANIFEST), "{ invalid").unwrap();
    fs::write(
        valid.join("mod.json"),
        r#"{"name":"valid","version":"1","default_enabled":true}"#,
    )
    .unwrap();

    let store =
        module::ModuleStore::open(AppDirs::under(temp.path()), ResourceRegistry::new()).unwrap();
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.list()[0].name(), "valid");
    assert_eq!(store.diagnostics().len(), 1);
    assert_eq!(store.diagnostics()[0].resource_type, "manifest");
    assert!(store.diagnostics()[0].reason.contains("invalid manifest"));

    fs::write(
        broken.join(module::MOD_MANIFEST),
        r#"{"name":"private/input","version":"1","default_enabled":false}"#,
    )
    .unwrap();
    store.rescan().unwrap();
    let diagnostics = store.diagnostics();
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].reason.contains("invalid mod name"));
    assert!(!diagnostics[0].reason.contains("private/input"));
}

#[test]
fn store_retains_first_duplicate_mod_name_and_reports_the_other() {
    let temp = tempdir().unwrap();
    let first = temp.path().join("mods").join("a");
    let duplicate = temp.path().join("mods").join("b");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&duplicate).unwrap();
    for root in [&first, &duplicate] {
        fs::write(
            root.join("mod.json"),
            r#"{"name":"same","version":"1","default_enabled":true}"#,
        )
        .unwrap();
    }

    let store =
        module::ModuleStore::open(AppDirs::under(temp.path()), ResourceRegistry::new()).unwrap();
    let list = store.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name(), "same");
    assert_eq!(list[0].root(), first.canonicalize().unwrap());
    assert_eq!(store.diagnostics().len(), 1);
    assert_eq!(store.diagnostics()[0].mod_name, "same");
    assert_eq!(
        store.diagnostics()[0].path,
        duplicate.canonicalize().unwrap().join("mod.json")
    );
    assert!(store.diagnostics()[0].reason.contains("duplicate Mod name"));
}
