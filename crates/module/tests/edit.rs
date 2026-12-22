use module::{
    AppDirs, Error, ModFiles, ModPackage, ResourceProvider, ResourceRegistry, ResourceSnapshot,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

struct TestProvider;
impl ResourceProvider for TestProvider {
    fn resource_type(&self) -> &str {
        "test"
    }
    fn default_root(&self) -> &'static str {
        "reject"
    }
    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let root = package.resource_dir("reject");
        if !root.exists() {
            return ResourceSnapshot::absent();
        }
        if root.join("reject.txt").exists() {
            return ResourceSnapshot::failed(vec![]);
        }
        ResourceSnapshot::loaded(None, vec![], None)
    }
    fn owns(&self, relative: &Path) -> bool {
        relative.starts_with("reject")
    }
}

fn store(root: &Path) -> module::ModuleStore {
    let mut registry = ResourceRegistry::new();
    registry.register(Arc::new(TestProvider)).unwrap();
    module::ModuleStore::open(AppDirs::under(root), registry).unwrap()
}

fn write_mod(root: &Path, name: &str, body: &str) {
    let dir = root.join("mods").join(name);
    fs::create_dir_all(dir.join("reject")).unwrap();
    fs::write(
        dir.join("mod.json"),
        format!(r#"{{"name":"{name}","version":"1","default_enabled":true}}"#),
    )
    .unwrap();
    fs::write(dir.join("reject").join("value.txt"), body).unwrap();
}

fn files(name: &str, body: &str, revision: Option<String>) -> ModFiles {
    let mut map = BTreeMap::new();
    map.insert(
        "mod.json".into(),
        format!(r#"{{"name":"{name}","version":"1","default_enabled":true}}"#),
    );
    map.insert("reject/value.txt".into(), body.into());
    ModFiles {
        name: name.to_owned(),
        files: map,
        revision,
    }
}

#[test]
fn invalid_mod_names_are_rejected_before_staging_a_direct_edit() {
    let temp = tempdir().unwrap();
    let store = store(temp.path());
    for name in ["../outside", "", "/absolute", "a.b"] {
        let draft = files(name, "modified", None);
        assert!(matches!(
            store.preview_mod(&draft),
            Err(Error::InvalidModName)
        ));
        assert!(matches!(store.install(draft), Err(Error::InvalidModName)));
    }
    assert!(store.list().is_empty());
    assert!(!temp.path().join("outside").exists());
}

#[test]
fn mismatched_manifest_name_cannot_redirect_an_edit() {
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "original");
    let store = store(temp.path());
    let mut draft = store.read_mod("demo").unwrap();
    draft.files.insert(
        module::MOD_MANIFEST.into(),
        r#"{"name":"other","version":"2","default_enabled":false}"#.into(),
    );
    assert!(matches!(store.preview_mod(&draft), Err(Error::Manifest(_))));
    assert!(matches!(store.update(draft), Err(Error::Manifest(_))));
    assert!(!temp.path().join("mods/other").exists());
    let installed = ModPackage::open(&temp.path().join("mods/demo"))
        .unwrap()
        .unwrap();
    assert_eq!(installed.name(), "demo");
    assert_eq!(installed.manifest().version, "1");
}

#[test]
fn read_and_update_preserves_raw_text_and_uses_revision() {
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "original");
    let store = store(temp.path());
    let current = store.read_mod("demo").unwrap();
    assert_eq!(current.files["reject/value.txt"], "original");
    assert!(current.revision.is_some());
    let mut changed = current.clone();
    changed
        .files
        .insert("reject/value.txt".into(), "changed".into());
    store.update(changed).unwrap();
    assert_eq!(
        fs::read_to_string(temp.path().join("mods/demo/reject/value.txt")).unwrap(),
        "changed"
    );
}

#[test]
fn partial_update_preserves_unedited_files() {
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "original");
    let store = store(temp.path());
    let current = store.read_mod("demo").unwrap();
    let mut partial = BTreeMap::new();
    partial.insert("reject/value.txt".into(), "changed".into());
    store
        .update(ModFiles {
            name: current.name.clone(),
            files: partial,
            revision: current.revision.clone(),
        })
        .unwrap();
    assert!(temp.path().join("mods/demo/mod.json").is_file());
    assert_eq!(
        fs::read_to_string(temp.path().join("mods/demo/reject/value.txt")).unwrap(),
        "changed"
    );

    let current = store.read_mod("demo").unwrap();
    let unchanged = store.update(current).unwrap();
    assert_eq!(unchanged, store.list()[0]);
    assert_eq!(
        fs::read_to_string(temp.path().join("mods/demo/reject/value.txt")).unwrap(),
        "changed"
    );
}

#[test]
fn rejects_unsafe_and_duplicate_case_paths() {
    let temp = tempdir().unwrap();
    let store = store(temp.path());
    let mut unsafe_files = files("demo", "x", None);
    unsafe_files.files.insert("../outside".into(), "x".into());
    assert!(store.install(unsafe_files).is_err());
    let mut duplicate = files("demo", "x", None);
    duplicate
        .files
        .insert("reject/VALUE.txt".into(), "x".into());
    assert!(store.install(duplicate).is_err());
    let mut absolute = files("demo", "x", None);
    absolute.files.insert("/tmp/outside".into(), "x".into());
    assert!(store.install(absolute).is_err());
}

#[test]
fn rejects_stale_revision_and_empty_edit() {
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "old");
    let store = store(temp.path());
    let current = store.read_mod("demo").unwrap();
    let mut stale = current.clone();
    stale.revision = Some("stale".into());
    assert!(store.update(stale).is_err());
    let empty = ModFiles {
        name: "demo".to_owned(),
        files: BTreeMap::new(),
        revision: current.revision,
    };
    assert!(store.update(empty).is_err());
}

#[test]
fn installs_a_new_mod_and_publishes_it() {
    let temp = tempdir().unwrap();
    let store = store(temp.path());
    let candidate = files("new", "value", None);
    let preview = store.preview_mod(&candidate).unwrap();
    assert_eq!(
        preview.target,
        temp.path().canonicalize().unwrap().join("mods/new")
    );
    assert!(!preview.target.exists());
    let package = store.install(candidate).unwrap();
    assert_eq!(package.name(), "new");
    assert_eq!(package.root(), preview.target);
    assert_eq!(package.manifest(), &preview.manifest);
    assert_eq!(store.snapshot().module("new").unwrap().package(), &package);
    assert!(temp.path().join("mods/new/mod.json").is_file());
    assert_eq!(store.list().len(), 1);
}

#[test]
fn preview_and_rejected_candidate_do_not_publish_or_modify_target() {
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "old");
    let store = store(temp.path());
    let current = store.read_mod("demo").unwrap();
    let mut candidate = current.clone();
    candidate
        .files
        .insert("reject/reject.txt".into(), "reject".into());
    assert!(store.preview_mod(&candidate).is_err());
    assert_eq!(
        fs::read_to_string(temp.path().join("mods/demo/reject/value.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        store.read_mod("demo").unwrap().files["reject/value.txt"],
        "old"
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlink_in_existing_mod() {
    use std::os::unix::fs::symlink;
    let temp = tempdir().unwrap();
    write_mod(temp.path(), "demo", "old");
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, "outside").unwrap();
    symlink(&outside, temp.path().join("mods/demo/link.txt")).unwrap();
    let store = store(temp.path());
    let result = store.read_mod("demo");
    assert!(matches!(result, Err(Error::UnsafePath(_))));
}

#[test]
fn rejects_unowned_files_and_aliases_before_writing() {
    let tmp = tempdir().unwrap();
    let store = store(tmp.path());
    for path in [
        "other/file.txt",
        "reject/./value.txt",
        "reject//value.txt",
        "reject\\value.txt",
        "reject/file/..",
    ] {
        let mut candidate = files("demo", "x", None);
        candidate.files.insert(path.into(), "y".into());
        assert!(store.preview_mod(&candidate).is_err(), "{path}");
        assert!(store.install(candidate).is_err(), "{path}");
        assert!(!tmp.path().join("mods/demo").exists());
    }
}

#[test]
fn reads_only_owned_text_and_preserves_unregistered_binary_files() {
    let tmp = tempdir().unwrap();
    let store = store(tmp.path());
    write_mod(tmp.path(), "demo", "old");
    let root = tmp.path().join("mods/demo");
    fs::write(root.join("other.bin"), [255, 0]).unwrap();
    store.rescan().unwrap();
    let mut draft = store.read_mod("demo").unwrap();
    assert!(!draft.files.contains_key("other.bin"));
    assert!(store.preview_mod(&draft).unwrap().files.is_empty());
    draft.files.insert("reject/value.txt".into(), "new".into());
    let preview = store.preview_mod(&draft).unwrap();
    assert_eq!(preview.files, ["reject/value.txt"]);
    assert_eq!(preview.target, root.canonicalize().unwrap());
    let package = store.update(draft).unwrap();
    assert_eq!(package.root(), preview.target);
    assert_eq!(package.read_file("reject/value.txt").unwrap(), b"new");
    assert_eq!(fs::read(root.join("other.bin")).unwrap(), [255, 0]);
}

#[test]
fn partial_updates_cannot_shadow_existing_files_by_case() {
    let tmp = tempdir().unwrap();
    write_mod(tmp.path(), "demo", "original");
    let store = store(tmp.path());
    let mut edit = store.read_mod("demo").unwrap();
    edit.files = [("reject/VALUE.txt".to_owned(), "wrong".to_owned())].into();
    assert!(store.preview_mod(&edit).is_err());
    assert!(store.update(edit).is_err());
    assert_eq!(
        fs::read_to_string(tmp.path().join("mods/demo/reject/value.txt")).unwrap(),
        "original"
    );
}
