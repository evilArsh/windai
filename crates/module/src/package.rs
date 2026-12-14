use super::error::{ModError, Result};
use super::manifest::{MOD_MANIFEST, Manifest, SubRoot};
use super::scan;
use mcp::{McpConfig, McpDefinition};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// An unpacked mod on disk
#[derive(Debug)]
pub struct Package {
    /// Canonical path to the mod directory
    pub root: PathBuf,
    pub manifest: Manifest,
}

impl Package {
    pub fn open(root: &Path, inputs: &mut scan::Inputs) -> Result<Option<Self>> {
        let path = root.join(MOD_MANIFEST);
        let Some(text) = inputs.read(&path)? else {
            return Ok(None);
        };
        let manifest = Manifest::parse(&text).map_err(|error| scan::error(&path, error))?;
        let root = fs::canonicalize(root).map_err(|error| scan::error(root, error))?;
        Ok(Some(Self { root, manifest }))
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.relative(&self.manifest.skills)
    }

    pub fn prompts_dir(&self) -> PathBuf {
        self.relative(&self.manifest.prompts)
    }

    fn mcp_dir(&self) -> PathBuf {
        self.relative(&self.manifest.mcp)
    }

    pub fn models_dir(&self) -> PathBuf {
        self.relative(&self.manifest.models)
    }

    pub fn mcp(&self) -> Result<Vec<McpDefinition>> {
        self.manifest
            .mcp_servers
            .iter()
            .map(|(name, server)| {
                let config = match (&server.command, &server.url) {
                    (Some(command), None) => self.stdio(name, command, &server.args)?,
                    (None, Some(url)) => McpConfig::StreamableHttp { url: url.clone() },
                    _ => {
                        return Err(ModError::ManifestField {
                            field: format!("mcp_servers.{name}"),
                            reason: "exactly one of command or url must be given".to_string(),
                        });
                    }
                };
                Ok(McpDefinition {
                    source: self.name().to_owned(),
                    name: name.clone(),
                    description: server.description.clone(),
                    config,
                })
            })
            .collect()
    }

    fn stdio(&self, name: &str, command: &str, extra: &[String]) -> Result<McpConfig> {
        let dir = self.mcp_dir().join(name);
        let cwd = if scan::metadata(&dir)?.is_some_and(|meta| meta.is_dir()) {
            self.within(&dir)?
        } else {
            self.root.clone()
        };
        let mut words = command.split_whitespace();
        let program = words
            .next()
            .ok_or_else(|| scan::error(&dir, "the command must name a program"))?;
        let program = self.command_word(&dir, program)?;
        let mut args = Vec::new();
        for word in words.chain(extra.iter().map(String::as_str)) {
            args.push(self.command_word(&dir, word)?);
        }
        Ok(McpConfig::Stdio {
            command: program,
            args,
            env: BTreeMap::new(),
            cwd,
        })
    }

    fn command_word(&self, dir: &Path, word: &str) -> Result<String> {
        let Some(relative) = word.strip_prefix("./") else {
            return Ok(word.to_owned());
        };
        let path = dir.join(relative);
        let resolved = self.within(&path)?;
        if !resolved.is_file() {
            return Err(scan::error(&path, "the command must be a file"));
        }
        resolved
            .to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| scan::error(&path, "the command path is not valid utf-8"))
    }

    fn relative(&self, sub_root: &SubRoot) -> PathBuf {
        let mut path = self.root.clone();
        for component in Path::new(sub_root.as_str()).components() {
            if let Component::Normal(name) = component {
                path.push(name);
            }
        }
        path
    }

    fn within(&self, path: &Path) -> Result<PathBuf> {
        let resolved = fs::canonicalize(path).map_err(|error| scan::error(path, error))?;
        if !resolved.starts_with(&self.root) {
            return Err(scan::error(
                path,
                format!(
                    "the resolved path {} leaves the mod directory",
                    resolved.display()
                ),
            ));
        }
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::{McpConfig, ModError, Package};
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
        let package = Package::open(tmp.path(), &mut Default::default())
            .expect("open the package")
            .expect("manifest");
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
                Package::open(tmp.path(), &mut Default::default()),
                Err(ModError::Resource { .. })
            ));
        }
    }
}
