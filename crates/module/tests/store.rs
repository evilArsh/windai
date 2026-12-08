use module::{ModuleStore, ResourceKind};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use utils::dirs::AppDirs;

fn install(root: &Path, name: &str, version: u32, prompt: &str) {
    let dir = root.join("mods").join(name);
    fs::create_dir_all(dir.join("prompts")).expect("create the prompt dir");
    fs::create_dir_all(dir.join("skills").join("alpha")).expect("create the skill dir");
    fs::write(
        dir.join("mod.json"),
        format!(r#"{{"name":"{name}","version":{version}}}"#),
    )
    .expect("write the manifest");
    fs::write(dir.join("prompts").join("guide.md"), prompt).expect("write the prompt");
    fs::write(
        dir.join("skills").join("alpha").join("SKILL.md"),
        "---\nname: alpha\ndescription: does things\n---\n\nbody\n",
    )
    .expect("write the skill");
}

fn enabled(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn store(tmp: &TempDir) -> ModuleStore {
    ModuleStore::open(AppDirs::under(tmp.path())).expect("open the store")
}

#[test]
fn opening_scans_the_mods_root() {
    let tmp = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "demo", 3, "hello");

    let store = store(&tmp);
    let list = store.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "demo");
    assert_eq!(list[0].version, 3);
    assert_eq!(list[0].instructions, 1);
    assert_eq!(list[0].skills, 1);

    let resources = store.resources(&enabled(&["demo"]));
    assert_eq!(resources.len(), 2);
    assert_eq!(resources[0].kind, ResourceKind::Instructions);
    assert_eq!(resources[0].id, "guide.md");
    assert_eq!(resources[0].version, 3);
    assert_eq!(resources[0].source, "demo");
    assert_eq!(resources[1].kind, ResourceKind::Skill);
    assert_eq!(resources[1].id, "alpha");
}

#[test]
fn resources_are_filtered_by_the_enabled_set() {
    let tmp = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "a1", 1, "a");
    install(tmp.path(), "b1", 1, "b");

    let store = store(&tmp);
    assert_eq!(store.resources(&enabled(&["a1"])).len(), 2);
    assert!(store.resources(&enabled(&[])).is_empty());
}

#[test]
fn every_mutation_advances_the_revision_even_without_changes() {
    let tmp = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "a1", 1, "a");
    let store = store(&tmp);

    let opened = store.revision();
    store.rescan().expect("rescan");
    assert!(store.revision() > opened);

    let rescanned = store.revision();
    store.rescan().expect("rescan");
    assert!(store.revision() > rescanned);

    let before_unload = store.revision();
    store.unload("a1").expect("unload");
    assert!(store.revision() > before_unload);
    assert!(store.list().is_empty());
}

#[test]
fn a_broken_mod_is_skipped() {
    let tmp = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "good", 1, "ok");
    install(tmp.path(), "bad", 0, "bad");

    let store = store(&tmp);
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.list()[0].name, "good");
}

#[test]
fn rescan_drops_mods_loaded_from_outside_the_mods_root() {
    let tmp = TempDir::new().expect("create a temp dir");
    let elsewhere = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "a1", 1, "a");
    install(elsewhere.path(), "b1", 1, "b");

    let store = store(&tmp);
    store
        .load(elsewhere.path().join("mods").join("b1"))
        .expect("load the external mod");
    assert_eq!(store.list().len(), 2);

    store.rescan().expect("rescan");
    assert_eq!(store.list().len(), 1);
    assert_eq!(store.list()[0].name, "a1");
}

#[test]
fn a_version_bump_alone_keeps_every_stamp() {
    let tmp = TempDir::new().expect("create a temp dir");
    install(tmp.path(), "a1", 1, "same");
    let store = store(&tmp);
    let before = store.resources(&enabled(&["a1"]));

    // 只改清单版本，不重写资源文件
    fs::write(
        tmp.path().join("mods").join("a1").join("mod.json"),
        r#"{"name":"a1","version":2}"#,
    )
    .expect("rewrite the manifest");
    store.rescan().expect("rescan");
    let after = store.resources(&enabled(&["a1"]));

    assert_eq!(before.len(), after.len());
    for (before, after) in before.iter().zip(after.iter()) {
        assert_eq!(before.stamp, after.stamp);
        assert_eq!(after.version, 2);
    }
}
