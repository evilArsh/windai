use module::{
    Manifest, ModId, ModInfo, ModPackage, ModSnapshot, ModuleSnapshot, ResourceDescriptor,
    ResourceDiagnostic, ResourceKey, ResourceProvider, ResourceRegistry, ResourceSnapshot,
    ResourceStatus, ResourceTypeId,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;
use tempfile::tempdir;
use utils::dirs::AppDirs;

struct TestProvider {
    kind: ResourceTypeId,
    root: &'static str,
    load: ResourceSnapshot,
}

impl ResourceProvider for TestProvider {
    fn resource_type(&self) -> ResourceTypeId {
        self.kind.clone()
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
    assert_eq!(m.id().unwrap(), ModId::new("demo").unwrap());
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
            Manifest::parse(&manifest).is_err(),
            "{name} must be rejected"
        );
    }
}

#[test]
fn registry_rejects_duplicate_type_and_root() {
    let mut registry = ResourceRegistry::new();
    let first = Arc::new(TestProvider {
        kind: ResourceTypeId::new("skills").unwrap(),
        root: "skills",
        load: ResourceSnapshot::absent(),
    });
    registry.register(first).unwrap();
    let duplicate_type = Arc::new(TestProvider {
        kind: ResourceTypeId::new("skills").unwrap(),
        root: "other",
        load: ResourceSnapshot::absent(),
    });
    assert!(registry.register(duplicate_type).is_err());
    let duplicate_root = Arc::new(TestProvider {
        kind: ResourceTypeId::new("other").unwrap(),
        root: "skills",
        load: ResourceSnapshot::absent(),
    });
    assert!(registry.register(duplicate_root).is_err());
}

#[test]
fn registry_exposes_registered_resource_conventions() {
    let mut registry = ResourceRegistry::new();
    registry
        .register(Arc::new(TestProvider {
            kind: ResourceTypeId::new("models").unwrap(),
            root: "models",
            load: ResourceSnapshot::absent(),
        }))
        .unwrap();
    registry
        .register(Arc::new(TestProvider {
            kind: ResourceTypeId::new("assets").unwrap(),
            root: "assets",
            load: ResourceSnapshot::absent(),
        }))
        .unwrap();

    assert_eq!(
        registry
            .iter()
            .map(|p| (p.resource_type().to_string(), p.default_root()))
            .collect::<Vec<_>>(),
        [("models".into(), "models"), ("assets".into(), "assets")]
    );
}

#[test]
fn active_view_filters_slots_and_downcasts_catalogs() {
    let mod_id = ModId::new("demo").unwrap();
    let kind = ResourceTypeId::new("skills").unwrap();
    let key = ResourceKey::new(mod_id.clone(), kind.clone(), "one").unwrap();
    let descriptor = ResourceDescriptor::new(key, "One", None);
    let diagnostic = ResourceDiagnostic::new(
        mod_id.clone(),
        ResourceTypeId::new("models").unwrap(),
        "models/catalog.json",
        "invalid catalog",
    );
    let info = ModInfo {
        id: mod_id.clone(),
        manifest: Manifest::parse(r#"{"name":"demo","version":"1","default_enabled":true}"#)
            .unwrap(),
        root: tempdir().unwrap().path().to_path_buf(),
    };
    let mut resources = BTreeMap::new();
    resources.insert(
        kind.clone(),
        ResourceSnapshot::loaded(
            Some("revision".into()),
            vec![descriptor],
            Some(Arc::new("catalog".to_owned())),
        ),
    );
    resources.insert(
        ResourceTypeId::new("models").unwrap(),
        ResourceSnapshot::failed(vec![diagnostic.clone()]),
    );
    let absent_kind = ResourceTypeId::new("prompts").unwrap();
    resources.insert(absent_kind.clone(), ResourceSnapshot::absent());
    let mut modules = BTreeMap::new();
    modules.insert(mod_id.clone(), ModSnapshot::new(info, resources));
    let snapshot = ModuleSnapshot::new(modules, vec![diagnostic]);

    let mut selected = BTreeSet::new();
    selected.insert(mod_id.clone());
    let active = snapshot.active(&selected);
    assert_eq!(
        active.catalog::<String>(&mod_id, &kind),
        Some(&"catalog".to_owned())
    );
    assert_eq!(
        active.status(&mod_id, &ResourceTypeId::new("models").unwrap()),
        Some(ResourceStatus::Failed)
    );
    assert!(
        active
            .catalog::<String>(&mod_id, &ResourceTypeId::new("models").unwrap())
            .is_none()
    );
    assert!(active.catalog::<String>(&mod_id, &absent_kind).is_none());
    assert_eq!(active.descriptors().count(), 1);
    assert_eq!(snapshot.diagnostics().len(), 1);

    selected.clear();
    let empty = snapshot.active(&selected);
    assert!(empty.catalog::<String>(&mod_id, &kind).is_none());
    assert_eq!(snapshot.modules().count(), 1);
}

struct DirectoryProvider {
    kind: ResourceTypeId,
    root: &'static str,
}

impl ResourceProvider for DirectoryProvider {
    fn resource_type(&self) -> ResourceTypeId {
        self.kind.clone()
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
                package.id().clone(),
                self.kind.clone(),
                root.join("invalid"),
                "invalid resource",
            )]);
        }
        ResourceSnapshot::loaded(
            fs::read_dir(root)
                .ok()
                .map(|entries| entries.count().to_string()),
            Vec::new(),
            Some(Arc::new(self.root.to_owned())),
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
            kind: ResourceTypeId::new("models").unwrap(),
            root: "models",
        }))
        .unwrap();
    registry
        .register(Arc::new(DirectoryProvider {
            kind: ResourceTypeId::new("skills").unwrap(),
            root: "skills",
        }))
        .unwrap();

    let store = module::ModuleStore::open(AppDirs::under(temp.path()), registry).unwrap();
    let id = ModId::new("demo").unwrap();
    let models = ResourceTypeId::new("models").unwrap();
    let skills = ResourceTypeId::new("skills").unwrap();
    let old = store.snapshot();
    assert_eq!(old.status(&id, &models), Some(ResourceStatus::Loaded));
    assert_eq!(old.status(&id, &skills), Some(ResourceStatus::Failed));
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.diagnostics().len(), 1);

    fs::remove_file(mod_root.join("skills").join("invalid")).unwrap();
    store.rescan().unwrap();
    assert_eq!(old.status(&id, &skills), Some(ResourceStatus::Failed));
    assert_eq!(
        store.snapshot().status(&id, &skills),
        Some(ResourceStatus::Loaded)
    );

    fs::remove_dir_all(mod_root.join("models")).unwrap();
    store.rescan().unwrap();
    assert_eq!(
        store.snapshot().status(&id, &models),
        Some(ResourceStatus::Absent)
    );

    let external = temp.path().join("external");
    fs::create_dir_all(&external).unwrap();
    fs::write(
        external.join("mod.json"),
        r#"{"name":"external","version":"1","default_enabled":false}"#,
    )
    .unwrap();
    let loaded = store.load(&external).unwrap();
    assert_eq!(loaded.id, ModId::new("external").unwrap());
    assert_eq!(store.list().len(), 2);
    store.unload(&loaded.id).unwrap();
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
    fs::write(broken.join("mod.json"), "{ invalid").unwrap();
    fs::write(
        valid.join("mod.json"),
        r#"{"name":"valid","version":"1","default_enabled":true}"#,
    )
    .unwrap();

    let store =
        module::ModuleStore::open(AppDirs::under(temp.path()), ResourceRegistry::new()).unwrap();
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.list()[0].id, ModId::new("valid").unwrap());
    assert_eq!(store.diagnostics().len(), 1);
    assert_eq!(
        store.diagnostics()[0].resource_type,
        ResourceTypeId::new("manifest").unwrap()
    );
    assert!(store.diagnostics()[0].reason.contains("invalid manifest"));
}

#[test]
fn store_retains_first_duplicate_mod_id_and_reports_the_other() {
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
    assert_eq!(list[0].root, first.canonicalize().unwrap());
    assert_eq!(store.diagnostics().len(), 1);
    assert_eq!(store.diagnostics()[0].mod_id, ModId::new("same").unwrap());
    assert_eq!(
        store.diagnostics()[0].path,
        duplicate.canonicalize().unwrap().join("mod.json")
    );
    assert!(store.diagnostics()[0].reason.contains("duplicate ModId"));
}
