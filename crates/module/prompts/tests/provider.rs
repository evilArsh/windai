use module::{ModPackage, ResourceStatus};
use module_prompts::{PromptCatalog, provider};
use std::fs;
use tempfile::TempDir;

fn package(tmp: &TempDir) -> ModPackage {
    fs::write(
        tmp.path().join("mod.json"),
        r#"{"name":"demo","version":"1","default_enabled":true}"#,
    )
    .unwrap();
    ModPackage::open(tmp.path()).unwrap().unwrap()
}

#[test]
fn supported_direct_files_are_ordered_and_nested_files_are_ignored() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    fs::create_dir_all(tmp.path().join("prompts/nested")).unwrap();
    fs::write(tmp.path().join("prompts/b.md"), "second").unwrap();
    fs::write(tmp.path().join("prompts/a.TXT"), "first").unwrap();
    fs::write(tmp.path().join("prompts/nested/ignored.md"), "ignored").unwrap();
    fs::write(tmp.path().join("prompts/skip.json"), "ignored").unwrap();

    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Loaded);
    let revision = load.revision().expect("prompt revision");
    let catalog = load.catalog::<PromptCatalog>().unwrap();
    assert_eq!(
        catalog
            .iter()
            .map(|prompt| prompt.key.local_id.as_str())
            .collect::<Vec<_>>(),
        ["a.TXT", "b.md"]
    );
    assert_eq!(catalog.iter().next().unwrap().content, "first");

    fs::write(tmp.path().join("prompts/b.md"), "changed").unwrap();
    let changed = provider().load(&package);
    assert_eq!(changed.status(), ResourceStatus::Loaded);
    assert_ne!(changed.revision(), Some(revision));
}

#[test]
fn invalid_utf8_in_a_supported_prompt_fails_the_provider() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    fs::create_dir_all(tmp.path().join("prompts")).unwrap();
    fs::write(tmp.path().join("prompts/bad.md"), [0xff, 0xfe]).unwrap();

    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Failed);
    assert!(load.diagnostics()[0].reason.contains("read prompt"));
}

#[test]
fn missing_root_is_absent_and_empty_root_is_loaded() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    assert_eq!(provider().load(&package).status(), ResourceStatus::Absent);
    fs::create_dir(tmp.path().join("prompts")).unwrap();
    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Loaded);
    assert!(load.revision().is_some());
    assert!(load.catalog::<PromptCatalog>().unwrap().is_empty());
}
