use crate::error::{ModError, Result};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor},
};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path};
use url::Url;
use utils::name::{is_lower_name, is_symbol};

/// 清单文件名
pub const MOD_MANIFEST: &str = "mod.json";
/// 默认的 mcp 子根目录
pub const MOD_MCP_DIR: &str = "./mcp";
/// 默认的 skills 子根目录
pub const MOD_SKILLS_DIR: &str = "./skills";
/// 默认的 prompts 子根目录
pub const MOD_PROMPTS_DIR: &str = "./prompts";
/// 默认的 models 子根目录
pub const MOD_MODELS_DIR: &str = "./models";
/// 可作为 prompt 读取的扩展名
pub const MOD_PROMPT_EXTS: [&str; 3] = ["md", "txt", "html"];

const NAME_MIN: usize = 2;
/// 名字与标识符的长度上限
const NAME_MAX: usize = 40;
/// 名字的字符集为 `^[a-z][a-z0-9_-]{1,39}$`
const NAME_HINT: &str = "must start with a lowercase letter and hold 2 to 40 characters from \
                         lowercase letters, digits, underscores and hyphens";
/// 标识符的字符集为 `^[a-zA-Z_][a-zA-Z0-9_-]{0,39}$`
const SYMBOL_HINT: &str = "must start with a letter or an underscore and hold at most 40 \
                           letters, digits, underscores or hyphens";
/// 命令行的每个词都不能向上跳出所在目录
const COMMAND_HINT: &str = "must not contain a `..` path component";
const MAX_DESCRIPTION_LEN: usize = 500;
const MIN_URL_LEN: usize = 8;
/// The manifest read from `mod.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Unique mod name, matching `^[a-z][a-z0-9_-]{1,39}$`.
    #[schemars(regex(pattern = "^[a-z][a-z0-9_-]{1,39}$"), length(min = 2, max = 40))]
    pub name: String,
    /// Monotonically increasing version, at least 1.
    #[schemars(range(min = 1))]
    pub version: u32,
    /// 新建主题时是否默认启用此 mod
    #[serde(default)]
    pub default_enabled: bool,
    /// Human readable description, at most 500 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Sub-root holding skills, relative to the mod directory.
    #[serde(default = "default_skills")]
    pub skills: SubRoot,
    /// Sub-root holding prompts, relative to the mod directory.
    #[serde(default = "default_prompts")]
    pub prompts: SubRoot,
    /// Sub-root holding mcp servers, relative to the mod directory.
    #[serde(default = "default_mcp")]
    pub mcp: SubRoot,
    /// Sub-root holding model provider files, relative to the mod directory.
    #[serde(default = "default_models")]
    pub models: SubRoot,
    /// MCP servers started for this mod.
    #[serde(
        default,
        deserialize_with = "servers",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub mcp_servers: BTreeMap<String, McpServer>,
}

/// A relative path inside the mod directory. Absolute paths and `..` are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "String")]
pub struct SubRoot(String);

impl SubRoot {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SubRoot {
    type Error = String;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        let inside = !value.is_empty()
            && Path::new(&value)
                .components()
                .all(|component| matches!(component, Component::CurDir | Component::Normal(_)));
        if inside {
            Ok(Self(value))
        } else {
            Err(format!(
                "{value:?} is not a relative path inside the mod directory"
            ))
        }
    }
}

/// One MCP server declared in `mod.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Command line whose first word is the program; a word starting with `./` is a file under
    /// `<mcp>/<server name>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Extra arguments appended after the words of `command`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Absolute URL of a streamable http server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

fn servers<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, McpServer>, D::Error> {
    struct Unique;
    impl<'de> Visitor<'de> for Unique {
        type Value = BTreeMap<String, McpServer>;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map of unique MCP server names")
        }
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut servers = BTreeMap::new();
            while let Some((name, server)) = map.next_entry::<String, McpServer>()? {
                if servers.contains_key(&name) {
                    return Err(de::Error::custom(format!("duplicate MCP server {name}")));
                }
                servers.insert(name, server);
            }
            Ok(servers)
        }
    }
    deserializer.deserialize_map(Unique)
}

impl Manifest {
    pub fn valid_name(name: &str) -> bool {
        (NAME_MIN..=NAME_MAX).contains(&name.len()) && is_lower_name(name)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let manifest: Manifest = serde_json::from_str(raw)
            .map_err(|error| ModError::ManifestShape(error.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        check(Self::valid_name(&self.name), "name", NAME_HINT)?;
        check(
            self.version >= 1,
            "version",
            "must be an integer greater than zero",
        )?;
        if let Some(description) = &self.description {
            check(
                description.chars().count() <= MAX_DESCRIPTION_LEN,
                "description",
                format!("must be at most {MAX_DESCRIPTION_LEN} characters"),
            )?;
        }
        for (key, server) in &self.mcp_servers {
            let field = format!("mcp_servers.{key}");
            check(key.len() <= NAME_MAX && is_symbol(key), &field, SYMBOL_HINT)?;
            match (&server.command, &server.url) {
                (Some(command), None) => {
                    check(
                        command.split_whitespace().next().is_some(),
                        format!("{field}.command"),
                        "must name a program",
                    )?;
                    for word in command.split_whitespace() {
                        check(path_word_ok(word), format!("{field}.command"), COMMAND_HINT)?;
                    }
                    for word in &server.args {
                        check(path_word_ok(word), format!("{field}.args"), COMMAND_HINT)?;
                    }
                }
                (None, Some(url)) => {
                    check(url.len() >= MIN_URL_LEN, &field, "the url is too short")?;
                    check(
                        Url::parse(url).is_ok(),
                        &field,
                        "the url is not a valid absolute uri",
                    )?;
                    check(
                        server.args.is_empty(),
                        &field,
                        "a remote server must not declare args",
                    )?;
                }
                _ => {
                    return Err(ModError::ManifestField {
                        field,
                        reason: "exactly one of command or url must be given".to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

fn default_skills() -> SubRoot {
    SubRoot(MOD_SKILLS_DIR.to_owned())
}

fn default_prompts() -> SubRoot {
    SubRoot(MOD_PROMPTS_DIR.to_owned())
}

fn default_mcp() -> SubRoot {
    SubRoot(MOD_MCP_DIR.to_owned())
}

fn default_models() -> SubRoot {
    SubRoot(MOD_MODELS_DIR.to_owned())
}

fn check(ok: bool, field: impl ToString, reason: impl ToString) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(ModError::ManifestField {
            field: field.to_string(),
            reason: reason.to_string(),
        })
    }
}

fn path_word_ok(value: &str) -> bool {
    !value.is_empty()
        && !Path::new(value)
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

#[cfg(test)]
mod tests {
    use super::{Manifest, McpServer};
    use crate::error::ModError;
    use std::collections::BTreeMap;

    fn manifest(raw: &str) -> Manifest {
        Manifest::parse(raw).expect("parse the manifest")
    }

    fn server(command: Option<&str>, args: &[&str], url: Option<&str>) -> McpServer {
        McpServer {
            description: None,
            command: command.map(str::to_owned),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            url: url.map(str::to_owned),
        }
    }

    #[test]
    fn omitted_sub_roots_take_the_defaults() {
        let manifest = manifest(r#"{"name":"demo","version":1}"#);
        assert_eq!(manifest.skills.as_str(), "./skills");
        assert_eq!(manifest.prompts.as_str(), "./prompts");
        assert_eq!(manifest.mcp.as_str(), "./mcp");
        assert_eq!(manifest.models.as_str(), "./models");
        assert!(manifest.mcp_servers.is_empty());
        assert_eq!(manifest.description, None);
    }

    #[test]
    fn invalid_names_are_rejected() {
        for name in ["", "Demo", "1demo", "d", "demo.x", "demo!"] {
            let raw = format!(r#"{{"name":"{name}","version":1}}"#);
            assert!(Manifest::parse(&raw).is_err(), "{name} must be rejected");
        }
    }

    #[test]
    fn a_name_holds_at_most_forty_characters() {
        let longest = format!(r#"{{"name":"{}","version":1}}"#, "a".repeat(40));
        assert_eq!(manifest(&longest).name.len(), 40);

        let longer = format!(r#"{{"name":"{}","version":1}}"#, "a".repeat(41));
        let result = Manifest::parse(&longer);
        assert!(matches!(result, Err(ModError::ManifestField { .. })));
    }

    #[test]
    fn a_version_below_one_is_rejected() {
        let result = Manifest::parse(r#"{"name":"demo","version":0}"#);
        assert!(matches!(result, Err(ModError::ManifestField { .. })));
    }

    #[test]
    fn a_long_description_is_rejected() {
        let description = "x".repeat(501);
        let raw = format!(r#"{{"name":"demo","version":1,"description":"{description}"}}"#);
        assert!(Manifest::parse(&raw).is_err());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let result = Manifest::parse(r#"{"name":"demo","version":1,"dependencies":{}}"#);
        assert!(matches!(result, Err(ModError::ManifestShape(_))));
    }

    #[test]
    fn a_sub_root_must_stay_inside_the_mod_directory() {
        for sub_root in ["../skills", "/skills", "skills/../..", ""] {
            let raw = format!(r#"{{"name":"demo","version":1,"skills":"{sub_root}"}}"#);
            let result = Manifest::parse(&raw);
            assert!(
                matches!(result, Err(ModError::ManifestShape(_))),
                "{sub_root} must be rejected"
            );
        }
        let raw = r#"{"name":"demo","version":1,"skills":"./shared/skills"}"#;
        assert_eq!(manifest(raw).skills.as_str(), "./shared/skills");
    }

    #[test]
    fn a_mcp_server_needs_exactly_one_of_command_and_url() {
        let mut servers = BTreeMap::new();
        servers.insert(
            "both".to_string(),
            server(Some("node"), &[], Some("https://a/b")),
        );
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_err());

        let mut servers = BTreeMap::new();
        servers.insert("neither".to_string(), server(None, &[], None));
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_err());
    }

    #[test]
    fn a_remote_server_must_not_declare_args() {
        let mut servers = BTreeMap::new();
        servers.insert(
            "remote".to_string(),
            server(None, &["--port"], Some("https://a/sse")),
        );
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_err());
    }

    #[test]
    fn an_invalid_url_is_rejected() {
        let mut servers = BTreeMap::new();
        servers.insert("remote".to_string(), server(None, &[], Some("not a url")));
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_err());
    }

    #[test]
    fn command_words_must_not_climb_out_of_the_server_directory() {
        for args in [&["../x"][..], &["./a/../../x"][..]] {
            let mut servers = BTreeMap::new();
            servers.insert("fetch".to_string(), server(Some("node"), args, None));
            let mut raw = manifest(r#"{"name":"demo","version":1}"#);
            raw.mcp_servers = servers;
            assert!(raw.validate().is_err(), "{args:?} must be rejected");
        }

        let mut servers = BTreeMap::new();
        servers.insert(
            "fetch".to_string(),
            server(Some("node"), &["./index.js"], None),
        );
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_ok());
    }

    #[test]
    fn a_mcp_server_name_must_be_a_symbol() {
        let mut servers = BTreeMap::new();
        servers.insert("mcp fetch".to_string(), server(Some("node"), &[], None));
        let mut raw = manifest(r#"{"name":"demo","version":1}"#);
        raw.mcp_servers = servers;
        assert!(raw.validate().is_err());
    }
}
