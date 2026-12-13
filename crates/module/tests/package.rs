use module::{McpConfig, ModError, Package};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("get the parent")).expect("create the parent dir");
    fs::write(path, content).expect("write the file");
}

fn package(raw: &str) -> (TempDir, Package) {
    let tmp = TempDir::new().expect("create a temp dir");
    write(&tmp.path().join("mod.json"), raw);
    let package = Package::open(tmp.path()).expect("open the package");
    (tmp, package)
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonicalize the path")
}

#[test]
fn the_sub_roots_default_to_the_standard_directories() {
    let (tmp, package) = package(r#"{"name":"demo","version":1}"#);
    let root = canonical(tmp.path());

    assert_eq!(package.name(), "demo");
    assert_eq!(package.version(), 1);
    assert_eq!(package.skills_dir(), root.join("skills"));
    assert_eq!(package.prompts_dir(), root.join("prompts"));
    assert_eq!(package.mcp_dir(), root.join("mcp"));
    assert!(package.skills_dir().is_absolute());
}

#[test]
fn declared_sub_roots_replace_the_defaults() {
    let raw = r#"{
        "name": "demo",
        "version": 2,
        "skills": "./shared/skills",
        "prompts": "prompt",
        "mcp": "./servers"
    }"#;
    let (tmp, package) = package(raw);
    let root = canonical(tmp.path());

    assert_eq!(package.skills_dir(), root.join("shared").join("skills"));
    assert_eq!(package.prompts_dir(), root.join("prompt"));
    assert_eq!(package.mcp_dir(), root.join("servers"));
}

#[test]
fn missing_resource_directories_yield_empty_lists() {
    let (_tmp, package) = package(r#"{"name":"demo","version":1}"#);
    assert!(package.skills().expect("read skills").is_empty());
    assert!(package.prompts().expect("read prompts").is_empty());
    assert!(package.mcp().expect("read the mcp servers").is_empty());
}

#[test]
fn skills_carry_their_metadata_and_absolute_file_path() {
    let (tmp, package) = package(r#"{"name":"demo","version":1}"#);
    let direct = tmp.path().join("skills").join("alpha");
    write(
        &direct.join("SKILL.md"),
        "---\nname: alpha\ndescription: first skill\nlicense: MIT\n---\n\nbody\n",
    );
    let nested = tmp.path().join("skills").join("group").join("beta");
    write(
        &nested.join("SKILL.md"),
        "---\nname: beta\ndescription: second skill\n---\n\nbody\n",
    );

    let skills = package.skills().expect("read skills");
    assert_eq!(skills.len(), 2);
    assert_eq!(skills[0].name, "alpha");
    assert_eq!(skills[0].description, "first skill");
    assert_eq!(skills[0].license.as_deref(), Some("MIT"));
    assert_eq!(
        skills[0].path,
        canonical(&direct.join("SKILL.md")).to_string_lossy()
    );
    assert_eq!(skills[1].name, "beta");
    assert_eq!(
        skills[1].path,
        canonical(&nested.join("SKILL.md")).to_string_lossy()
    );
}

#[test]
fn prompts_are_read_in_file_name_order_and_filtered_by_extension() {
    let (tmp, package) = package(r#"{"name":"demo","version":1}"#);
    let dir = tmp.path().join("prompts");
    write(&dir.join("b.md"), "second");
    write(&dir.join("a.txt"), "first");
    write(&dir.join("c.html"), "third");
    write(&dir.join("d.json"), "ignored");
    write(&dir.join("sub").join("e.md"), "ignored");

    let prompts = package.prompts().expect("read prompts");
    let contents: Vec<&str> = prompts
        .iter()
        .map(|prompt| prompt.content.as_str())
        .collect();
    assert_eq!(contents, ["first", "second", "third"]);
    let expected: Vec<String> = ["a.txt", "b.md", "c.html"]
        .map(|name| canonical(&dir.join(name)).to_string_lossy().into_owned())
        .to_vec();
    let paths: Vec<String> = prompts.into_iter().map(|prompt| prompt.path).collect();
    assert_eq!(paths, expected);
}

#[test]
fn mcp_servers_are_resolved_against_the_mod_directory() {
    let raw = r#"{
        "name": "demo",
        "version": 1,
        "mcp_servers": {
            "mcp_fetch": { "command": "node ./index.js" },
            "mcp_sse": { "url": "https://example.com/sse" },
            "mcp_time": { "command": "npx", "args": ["time"] }
        }
    }"#;
    let (tmp, package) = package(raw);
    let root = canonical(tmp.path());
    let entry = root.join("mcp").join("mcp_fetch").join("index.js");
    write(&entry, "");
    let entry = canonical(&entry);

    let servers = package.mcp().expect("read the mcp servers");
    assert!(servers.iter().all(|server| server.source == "demo"));
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    assert_eq!(names, ["mcp_fetch", "mcp_sse", "mcp_time"]);

    assert_eq!(
        servers[0].config,
        McpConfig::Stdio {
            command: "node".to_string(),
            args: vec![entry.to_string_lossy().into_owned()],
            env: Default::default(),
            cwd: root.join("mcp").join("mcp_fetch"),
        }
    );
    assert_eq!(
        servers[1].config,
        McpConfig::StreamableHttp {
            url: "https://example.com/sse".to_string(),
        }
    );
    assert_eq!(
        servers[2].config,
        McpConfig::Stdio {
            command: "npx".to_string(),
            args: vec!["time".to_string()],
            env: Default::default(),
            cwd: root.clone(),
        }
    );
}

#[test]
fn a_missing_command_file_is_reported() {
    let raw = r#"{
        "name": "demo",
        "version": 1,
        "mcp_servers": { "mcp_fetch": { "command": "node ./index.js" } }
    }"#;
    let (tmp, package) = package(raw);
    fs::create_dir_all(tmp.path().join("mcp").join("mcp_fetch")).expect("create the mcp dir");

    assert!(matches!(package.mcp(), Err(ModError::Resource { .. })));
}

#[test]
fn a_sub_root_leaving_the_mod_directory_is_rejected() {
    for sub_root in ["../skills", "/skills"] {
        let raw = format!(r#"{{"name":"demo","version":1,"skills":"{sub_root}"}}"#);
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp.path().join("mod.json"), &raw);
        assert!(matches!(
            Package::open(tmp.path()),
            Err(ModError::ManifestShape(_))
        ));
    }
}

#[test]
fn a_missing_manifest_is_reported() {
    let tmp = TempDir::new().expect("create a temp dir");
    assert!(matches!(
        Package::open(tmp.path()),
        Err(ModError::ManifestIo { .. })
    ));
}
