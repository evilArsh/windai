use module::{ModuleStore, ResourceKind};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::ptr;
use std::time::{Duration, UNIX_EPOCH};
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

#[test]
fn scan_retains_only_failed_installations_and_rejects_duplicate_declarations() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    install(tmp.path(), "good", 1, "old");
    install(tmp.path(), "bad", 1, "valid");
    let store = store(&tmp);
    let original = store.snapshot();
    install(tmp.path(), "good", 2, "new");
    install(tmp.path(), "bad", 2, "illegal\0");
    assert!(store.load(dirs.mod_root("bad")).is_err());
    assert_eq!(store.revision(), original.revision);
    store.rescan().expect("partial update");
    let current = store.snapshot();
    let contents = |view: &module::View| {
        view.modules()
            .map(|(_, loaded)| loaded.prompts[0].content.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(contents(&original), ["valid", "old"]);
    assert_eq!(contents(&current), ["valid", "new"]);
    let duplicate = dirs.mod_root("duplicate");
    fs::create_dir(&duplicate).expect("second path");
    fs::write(duplicate.join("mod.json"), r#"{"name":"good","version":2}"#).expect("duplicate");
    let error = store.rescan().expect_err("conflict").to_string();
    assert!(
        error.contains("duplicate") && error.contains(&dirs.mod_root("good").display().to_string())
    );
    assert_eq!(store.revision(), current.revision);
    fs::rename(dirs.mods_root(), tmp.path().join("offline")).expect("simulate unavailable root");
    assert!(store.rescan().is_err());
    assert_eq!(store.revision(), current.revision);
}

#[test]
fn duplicate_resources_and_malformed_files_reject_the_whole_package() {
    let tmp = TempDir::new().expect("temp dir");
    let dirs = AppDirs::under(tmp.path());
    install(tmp.path(), "demo", 1, "old");
    let store = store(&tmp);
    let root = dirs.mod_root("demo");
    let second = root.join("skills").join("other");
    fs::create_dir(&second).expect("new skill");
    let skill = second.join("SKILL.md");
    for content in ["bad", "---\nname: alpha\ndescription: same\n---"] {
        fs::write(&skill, content).expect("write skill");
        assert!(
            store
                .load(&root)
                .expect_err("bad skill")
                .to_string()
                .contains("SKILL.md")
        );
    }
    fs::remove_file(skill).expect("delete skill");
    let models = root.join("models");
    fs::create_dir(&models).expect("models");
    let provider = models.join("provider.json");
    for content in [
        "{",
        r#"{"adapter":"openai_completion","api_key":"key","base_url":"url","models":[{"name":"chat"},{"name":"chat"}]}"#,
    ] {
        fs::write(&provider, content).expect("write model");
        assert!(
            store
                .load(&root)
                .expect_err("bad model")
                .to_string()
                .contains("provider.json")
        );
    }
    fs::remove_file(provider).expect("remove model");
    fs::write(root.join("mod.json"),r#"{"name":"demo","version":1,"mcp_servers":{"x":{"command":"one"},"x":{"command":"two"}}}"#).expect("duplicate server");
    assert!(store.load(&root).is_err());
}

#[test]
fn rescan_reuses_unchanged_mods_and_detects_nested_edits_and_new_files() {
    let tmp = TempDir::new().expect("temp");
    install(tmp.path(), "alpha", 1, "same");
    install(tmp.path(), "beta", 1, "same");
    let root = tmp.path().join("mods/alpha");
    let store = store(&tmp);
    let old = store.snapshot();
    store.rescan().expect("unchanged");
    let unchanged = store.snapshot();
    assert!(ptr::eq(
        old.get("alpha").expect("alpha"),
        unchanged.get("alpha").expect("alpha")
    ));
    let skill = root.join("skills/alpha/SKILL.md");
    fs::write(&skill, "---\nname: alpha\ndescription: new contents\n---\n").expect("edit skill");
    store.rescan().expect("nested edit");
    let changed = store.snapshot();
    assert_eq!(
        changed.get("alpha").expect("alpha").skills[0].description,
        "new contents"
    );
    assert!(ptr::eq(
        old.get("beta").expect("beta"),
        changed.get("beta").expect("beta")
    ));
    fs::write(root.join("prompts/new.md"), "new").expect("add prompt");
    store.rescan().expect("new file");
    assert_eq!(
        store.snapshot().get("alpha").expect("alpha").prompts.len(),
        2
    );
    fs::remove_file(skill).expect("remove skill");
    store.rescan().expect("removed file");
    assert!(
        store
            .snapshot()
            .get("alpha")
            .expect("alpha")
            .skills
            .is_empty()
    );
    let models = root.join("models");
    fs::create_dir(&models).expect("models");
    fs::write(models.join("local.json"),r#"{"adapter":"openai_completion","api_key":"key","base_url":"http://localhost","models":[{"name":"chat"}]}"#).expect("provider");
    store.rescan().expect("new directory");
    assert_eq!(
        store.snapshot().get("alpha").expect("alpha").models.len(),
        1
    );
}

#[test]
fn touching_a_prompt_does_not_change_the_visible_resources() {
    let tmp = TempDir::new().expect("temp");
    install(tmp.path(), "alpha", 1, "same");
    let store = store(&tmp);
    let old = store.snapshot();
    let path = tmp.path().join("mods/alpha/prompts/guide.md");
    let file = fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(10))
        .expect("touch");
    store.rescan().expect("rescan");
    let new = store.snapshot();
    let a = old.get("alpha").expect("alpha");
    let b = new.get("alpha").expect("alpha");
    assert_ne!(
        a.prompts[0].stamp.modified_ns,
        b.prompts[0].stamp.modified_ns
    );
    assert!(a.same_resources(b));
}
