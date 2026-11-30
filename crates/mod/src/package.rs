use crate::error::{ModError, Result};
use crate::manifest::{MOD_MANIFEST, MOD_PROMPT_EXTS, Manifest, SubRoot};
use crate::skills::{self, SkillsMeta};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use wind_mcp::{McpConfig, McpDefinition};

/// 一个解压到目录中的 mod
#[derive(Debug, Clone)]
pub struct Package {
    /// mod 目录的绝对路径
    pub root: PathBuf,
    /// 清单原文
    pub manifest_raw: String,
    /// 解析后的清单
    pub manifest: Manifest,
}

impl Package {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let root = fs::canonicalize(&root).map_err(|error| ModError::Resource {
            path: root.display().to_string(),
            reason: error.to_string(),
        })?;
        let manifest_path = root.join(MOD_MANIFEST);
        let manifest_raw =
            fs::read_to_string(&manifest_path).map_err(|error| ModError::ManifestIo {
                path: manifest_path.clone(),
                error,
            })?;
        let manifest = Manifest::parse(&manifest_raw)?;
        Ok(Self {
            root,
            manifest_raw,
            manifest,
        })
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn version(&self) -> u32 {
        self.manifest.version
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.relative(&self.manifest.skills)
    }

    pub fn prompts_dir(&self) -> PathBuf {
        self.relative(&self.manifest.prompts)
    }

    pub fn mcp_dir(&self) -> PathBuf {
        self.relative(&self.manifest.mcp)
    }

    pub fn skills(&self) -> Vec<SkillsMeta> {
        skills::scan(&self.skills_dir())
    }

    pub fn prompts(&self) -> Result<Vec<String>> {
        let dir = self.prompts_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(self.resource(&dir, error)),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| self.resource(&dir, error))?;
            let path = entry.path();
            if !path.is_file() || !is_prompt(&path) {
                continue;
            }
            files.push((entry.file_name(), self.within(&path)?));
        }
        files.sort_by(|left, right| left.0.cmp(&right.0));
        files
            .into_iter()
            .map(|(_, path)| fs::read_to_string(&path).map_err(|error| self.resource(&path, error)))
            .collect()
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
                    name: name.clone(),
                    description: None,
                    config,
                })
            })
            .collect()
    }

    fn stdio(&self, name: &str, command: &str, extra: &[String]) -> Result<McpConfig> {
        let dir = self.mcp_dir().join(name);
        let cwd = if dir.is_dir() {
            self.within(&dir)?
        } else {
            self.root.clone()
        };
        let mut words = command.split_whitespace();
        let program = words
            .next()
            .ok_or_else(|| self.resource(&dir, "the command must name a program"))?;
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

    /// `./` 开头的词取自该服务目录
    fn command_word(&self, dir: &Path, word: &str) -> Result<String> {
        let Some(relative) = word.strip_prefix("./") else {
            return Ok(word.to_owned());
        };
        let path = dir.join(relative);
        let resolved = self.within(&path)?;
        if !resolved.is_file() {
            return Err(self.resource(&path, "the command must be a file"));
        }
        resolved
            .to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| self.resource(&path, "the command path is not valid utf-8"))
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
        let resolved = fs::canonicalize(path).map_err(|error| self.resource(path, error))?;
        if !resolved.starts_with(&self.root) {
            return Err(self.resource(
                path,
                format!(
                    "the resolved path {} leaves the mod directory",
                    resolved.display()
                ),
            ));
        }
        Ok(resolved)
    }

    fn resource(&self, path: &Path, reason: impl ToString) -> ModError {
        ModError::Resource {
            path: path.display().to_string(),
            reason: reason.to_string(),
        }
    }
}

fn is_prompt(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| {
        MOD_PROMPT_EXTS
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(extension))
    })
}
