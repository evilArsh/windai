use module::{ModPackage, ResourceStatus};
use module_skills::{SkillCatalog, provider, resource_type};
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

fn write_skill(root: &std::path::Path, name: &str, body: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {body}\n---\nbody\n"),
    )
    .unwrap();
}

#[test]
fn nested_skills_build_a_typed_catalog() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    write_skill(&tmp.path().join("skills"), "alpha", "first");
    write_skill(&tmp.path().join("skills/group"), "beta", "second");

    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Loaded);
    let revision = load.revision().expect("skill revision");
    let catalog = load.catalog::<SkillCatalog>().unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(
        catalog
            .iter()
            .map(|skill| skill.key.local_id.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "beta"]
    );
    assert_eq!(
        catalog.iter().next().unwrap().path,
        std::path::Path::new("alpha/SKILL.md")
    );

    fs::write(
        tmp.path().join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: first\n---\nchanged body\n",
    )
    .unwrap();
    let changed = provider().load(&package);
    assert_eq!(changed.status(), ResourceStatus::Loaded);
    assert_ne!(changed.revision(), Some(revision));
}

#[test]
fn malformed_frontmatter_fails_only_skills() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    fs::create_dir_all(tmp.path().join("skills/bad")).unwrap();
    fs::write(tmp.path().join("skills/bad/SKILL.md"), "no frontmatter").unwrap();

    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Failed);
    assert!(load.catalog::<SkillCatalog>().is_none());
    assert!(load.diagnostics()[0].reason.contains("frontmatter"));
}

#[test]
fn duplicate_skill_names_fail_the_catalog() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    write_skill(&tmp.path().join("skills/one"), "same", "one");
    write_skill(&tmp.path().join("skills/two"), "same", "two");

    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Failed);
    assert!(load.diagnostics()[0].reason.contains("duplicate"));
}

#[test]
fn missing_root_is_absent_and_empty_root_is_loaded() {
    let tmp = TempDir::new().unwrap();
    let package = package(&tmp);
    assert_eq!(provider().load(&package).status(), ResourceStatus::Absent);
    fs::create_dir(tmp.path().join("skills")).unwrap();
    let load = provider().load(&package);
    assert_eq!(load.status(), ResourceStatus::Loaded);
    assert!(load.revision().is_some());
    assert_eq!(load.descriptors().len(), 0);
    assert_eq!(resource_type().as_str(), "skills");
}
