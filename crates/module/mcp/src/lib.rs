use mcp::{McpConfig, McpDefinition, ServerId};
use module::{
    ActiveView, ModPackage, ResourceDescriptor, ResourceDiagnostic, ResourceKey, ResourceProvider,
    ResourceSnapshot, ResourceTypeId,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use url::Url;
use utils::name::is_file_component;

const ROOT: &str = "mcp";
pub const SERVERS_FILE: &str = "servers.json";

#[derive(Clone, Debug, Default)]
pub struct McpCatalog {
    definitions: BTreeMap<String, McpDefinition>,
}

impl McpCatalog {
    pub fn get(&self, name: &str) -> Option<&McpDefinition> {
        self.definitions.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = &McpDefinition> {
        self.definitions.values()
    }

    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }
}

pub fn definitions(view: &ActiveView) -> impl Iterator<Item = &McpDefinition> {
    view.modules()
        .filter_map(|(id, _)| view.catalog::<McpCatalog>(id, &resource_type()))
        .flat_map(McpCatalog::iter)
}

pub fn server<'a>(view: &'a ActiveView, id: &ServerId) -> Option<&'a McpDefinition> {
    let mod_id = module::ModId::new(id.source.clone()).ok()?;
    view.catalog::<McpCatalog>(&mod_id, &resource_type())?
        .get(&id.name)
}

pub fn provider() -> Arc<dyn ResourceProvider> {
    Arc::new(McpProvider)
}

pub fn resource_type() -> ResourceTypeId {
    ResourceTypeId::new(ROOT).expect("mcp is a valid resource type")
}

/// Map each MCP server name to its connection settings. Names must be valid single directory names
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ServersFile(BTreeMap<String, ServerSpec>);

/// Specify exactly one transport, a local command or a remote URL
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerSpec {
    /// Optional summary of the capabilities this server provides
    #[serde(default)]
    description: Option<String>,
    /// Program and whitespace-separated arguments. Resolve ./ from the server directory or, if absent, the Mod root
    #[serde(default)]
    command: Option<String>,
    /// Additional arguments for the local command. Each entry stays intact even if it contains spaces
    #[serde(default)]
    args: Vec<String>,
    /// Environment variables to set for the local server process
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// HTTP or HTTPS endpoint for a remote server. Omit command, args and env
    #[serde(default)]
    url: Option<String>,
}

struct McpProvider;

impl ResourceProvider for McpProvider {
    fn resource_type(&self) -> ResourceTypeId {
        resource_type()
    }

    fn default_root(&self) -> &'static str {
        ROOT
    }

    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let root = package.resource_dir(ROOT);
        if !root.exists() {
            return ResourceSnapshot::absent();
        }
        if !root.is_dir() {
            return ResourceSnapshot::failed(vec![diagnostic(
                package,
                root,
                "MCP resource root is not a directory",
            )]);
        }

        let path = root.join(SERVERS_FILE);
        if !path.exists() {
            return loaded_catalog(package, BTreeMap::new(), &[]);
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                return ResourceSnapshot::failed(vec![diagnostic(
                    package,
                    path,
                    format!("cannot read {SERVERS_FILE}: {error}"),
                )]);
            }
        };
        let ServersFile(specs) = match serde_json::from_str(&text) {
            Ok(specs) => specs,
            Err(error) => {
                return ResourceSnapshot::failed(vec![diagnostic(
                    package,
                    path,
                    format!("invalid {SERVERS_FILE}: {error}"),
                )]);
            }
        };

        let mut definitions = BTreeMap::new();
        for (name, spec) in specs {
            let definition = match parse_definition(package, &root, &name, spec) {
                Ok(definition) => definition,
                Err(reason) => {
                    return ResourceSnapshot::failed(vec![diagnostic(
                        package,
                        path,
                        format!("invalid MCP server {name}: {reason}"),
                    )]);
                }
            };
            definitions.insert(name, definition);
        }
        loaded_catalog(package, definitions, text.as_bytes())
    }

    fn owns(&self, relative: &Path) -> bool {
        relative.parent() == Some(Path::new(ROOT))
            && relative.file_name() == Some(SERVERS_FILE.as_ref())
    }
}

fn loaded_catalog(
    package: &ModPackage,
    definitions: BTreeMap<String, McpDefinition>,
    bytes: &[u8],
) -> ResourceSnapshot {
    let catalog = McpCatalog { definitions };
    let descriptors = catalog
        .iter()
        .map(|definition| {
            let key = ResourceKey::new(
                package.id().clone(),
                resource_type(),
                definition.name.clone(),
            )
            .expect("MCP server names are non-empty");
            ResourceDescriptor::new(key, definition.name.clone(), definition.description.clone())
        })
        .collect();
    let revision = (!bytes.is_empty()).then(|| {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    });
    ResourceSnapshot::loaded(revision, descriptors, Some(Arc::new(catalog)))
}

fn diagnostic(
    package: &ModPackage,
    path: PathBuf,
    reason: impl Into<String>,
) -> ResourceDiagnostic {
    ResourceDiagnostic::new(package.id().clone(), resource_type(), path, reason)
}

fn parse_definition(
    package: &ModPackage,
    root: &Path,
    name: &str,
    spec: ServerSpec,
) -> std::result::Result<McpDefinition, String> {
    if !is_file_component(name) {
        return Err("server name must be a single path component".into());
    }
    let config = match (spec.command, spec.url) {
        (Some(command), None) => parse_stdio(package, root, name, &command, spec.args, spec.env)?,
        (None, Some(url)) => {
            if !spec.args.is_empty() || !spec.env.is_empty() {
                return Err("URL definitions cannot include args or env".into());
            }
            let parsed = Url::parse(&url).map_err(|error| format!("invalid URL: {error}"))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
                return Err("URL must use http or https and include a host".into());
            }
            McpConfig::StreamableHttp { url }
        }
        (Some(_), Some(_)) => return Err("exactly one of command or url is required".into()),
        (None, None) => return Err("one of command or url is required".into()),
    };
    Ok(McpDefinition {
        source: package.id().to_string(),
        name: name.to_owned(),
        description: spec.description,
        config,
    })
}

fn parse_stdio(
    package: &ModPackage,
    root: &Path,
    name: &str,
    command: &str,
    extra_args: Vec<String>,
    env: BTreeMap<String, String>,
) -> std::result::Result<McpConfig, String> {
    let mut words = command.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| "command must name a program".to_string())?;
    let server_dir = root.join(name);
    let base = match fs::symlink_metadata(&server_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err("MCP server directory must not be a symlink".into());
        }
        Ok(metadata) if metadata.is_dir() => server_dir,
        Ok(_) => return Err("MCP server directory is not a directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => package.root().to_path_buf(),
        Err(error) => return Err(format!("cannot inspect working directory: {error}")),
    };
    let cwd =
        fs::canonicalize(&base).map_err(|error| format!("invalid working directory: {error}"))?;
    if !cwd.starts_with(package.root()) {
        return Err("MCP server working directory escapes the Mod root".into());
    }
    let command = resolve_word(package, &base, program)?;
    let mut args = Vec::new();
    for word in words.chain(extra_args.iter().map(String::as_str)) {
        args.push(resolve_word(package, &base, word)?);
    }
    Ok(McpConfig::Stdio {
        command,
        args,
        env,
        cwd,
    })
}

fn resolve_word(
    package: &ModPackage,
    base: &Path,
    word: &str,
) -> std::result::Result<String, String> {
    let path = Path::new(word);
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("path escapes the Mod root: {word}"));
    }
    if path.components().next() != Some(Component::CurDir) {
        return Ok(word.to_owned());
    }
    let path = base.join(path);
    let resolved =
        fs::canonicalize(&path).map_err(|error| format!("cannot resolve {word}: {error}"))?;
    if !resolved.starts_with(package.root()) {
        return Err(format!("path escapes the Mod root: {word}"));
    }
    if !resolved.is_file() {
        return Err(format!("command path is not a file: {word}"));
    }
    resolved
        .to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| "command path is not valid UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use module::{AppDirs, ModuleStore, ResourceRegistry, ResourceStatus};
    use std::fs;
    use tempfile::TempDir;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn setup(servers: &str) -> (TempDir, ModuleStore) {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        write(
            &mod_root.join(module::MOD_MANIFEST),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        );
        if !servers.is_empty() {
            write(&mod_root.join(ROOT).join(SERVERS_FILE), servers);
        }
        let mut registry = ResourceRegistry::new();
        registry.register(provider()).unwrap();
        let store = ModuleStore::open(AppDirs::under(tmp.path()), registry).unwrap();
        (tmp, store)
    }

    #[test]
    fn loads_stdio_and_streamable_http_definitions() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("mods/demo");
        write(
            &root.join(module::MOD_MANIFEST),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        );
        write(&root.join("mcp/fetch/server.js"), "");
        write(
            &root.join(ROOT).join(SERVERS_FILE),
            r#"{
          "fetch": {"command":"node ./server.js", "args":["--safe"], "env":{"API_KEY":"secret"}},
          "remote": {"url":"https://example.com/mcp"}
        }"#,
        );
        let mut registry = ResourceRegistry::new();
        registry.register(provider()).unwrap();
        let store = ModuleStore::open(AppDirs::under(tmp.path()), registry).unwrap();
        let selected = store.list().into_iter().map(|info| info.id).collect();
        let view = store.snapshot().active(&selected);
        let values: Vec<_> = definitions(&view).collect();
        assert_eq!(values.len(), 2);
        let fetch = values.iter().find(|item| item.name == "fetch").unwrap();
        match &fetch.config {
            McpConfig::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                assert_eq!(command, "node");
                assert!(args[0].ends_with("mcp/fetch/server.js"));
                assert_eq!(args[1], "--safe");
                assert!(cwd.ends_with("mcp/fetch"));
                assert_eq!(env["API_KEY"], "secret");
            }
            _ => panic!("expected stdio"),
        }
        assert!(matches!(
            values
                .iter()
                .find(|item| item.name == "remote")
                .unwrap()
                .config,
            McpConfig::StreamableHttp { .. }
        ));
    }

    #[test]
    fn invalid_server_definition_is_failed_and_diagnosed() {
        let (_tmp, store) = setup(r#"{"bad":{"command":"node","url":"https://example.com"}}"#);
        let info = store.list().into_iter().next().unwrap();
        assert_eq!(
            store.snapshot().status(&info.id, &resource_type()),
            Some(ResourceStatus::Failed)
        );
        assert!(!store.diagnostics().is_empty());
    }

    #[test]
    fn editing_keeps_raw_server_values() {
        let raw = r#"{
          "local":{"description":"local","command":"node --token=private","args":["--private=argument","--other"],"env":{"TOKEN":"env-secret","API_TOKEN":"api-secret","SERVICE_TOKEN":"service-secret"}},
          "remote":{"url":"https://user:password@example.com/mcp?token=url-secret"}
        }"#;
        let (_tmp, store) = setup(raw);
        let id = store.list().pop().unwrap().id;
        let draft = store.read_mod(&id).unwrap();
        assert_eq!(draft.files[&format!("{ROOT}/{SERVERS_FILE}")], raw);
        assert!(store.preview_mod(&draft).unwrap().files.is_empty());
    }

    #[test]
    fn rejects_parent_components_but_keeps_ordinary_arguments() {
        for word in ["..", "folder/..", "sub/../file", "../file"] {
            let input = serde_json::json!({"test":{"command":"node","args":[word]}});
            let (_tmp, store) = setup(&input.to_string());
            assert!(!store.diagnostics().is_empty(), "{word}");
        }
        let (_tmp, store) = setup(r#"{"test":{"command":"node","args":["--flag","v1..2"]}}"#);
        assert!(store.diagnostics().is_empty());
    }

    #[test]
    fn relative_command_must_stay_inside_the_mod() {
        let (_tmp, store) = setup(r#"{"bad":{"command":"node ../outside.js"}}"#);
        assert_eq!(
            store
                .snapshot()
                .modules()
                .next()
                .unwrap()
                .1
                .resource(&resource_type())
                .unwrap()
                .status(),
            ResourceStatus::Failed
        );
    }

    #[test]
    fn url_definition_rejects_stdio_only_fields() {
        let (_tmp, store) = setup(r#"{"bad":{"url":"https://example.com/mcp","args":["x"]}}"#);
        let info = store.list().into_iter().next().unwrap();
        assert_eq!(
            store.snapshot().status(&info.id, &resource_type()),
            Some(ResourceStatus::Failed)
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_server_directory_is_rejected() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("mods/demo");
        write(
            &root.join(module::MOD_MANIFEST),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        );
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(root.join("mcp")).unwrap();
        symlink(&outside, root.join("mcp/evil")).unwrap();
        write(
            &root.join(ROOT).join(SERVERS_FILE),
            r#"{"evil":{"command":"node"}}"#,
        );

        let mut registry = ResourceRegistry::new();
        registry.register(provider()).unwrap();
        let store = ModuleStore::open(AppDirs::under(tmp.path()), registry).unwrap();
        let info = store.list().into_iter().next().unwrap();
        assert_eq!(
            store.snapshot().status(&info.id, &resource_type()),
            Some(ResourceStatus::Failed)
        );
    }
}
