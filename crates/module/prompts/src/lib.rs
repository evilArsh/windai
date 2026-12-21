mod catalog;

pub use catalog::{Prompt, PromptCatalog};

use module::{
    ActiveView, ModPackage, ResourceDescriptor, ResourceDiagnostic, ResourceKey, ResourceProvider,
    ResourceSnapshot, ResourceTypeId,
};
use sha2::{Digest, Sha256};
use std::any::Any;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ROOT: &str = "prompts";
pub const EXTENSIONS: [&str; 3] = ["md", "txt", "html"];

pub fn resource_type() -> ResourceTypeId {
    ResourceTypeId::new(ROOT).expect("the built-in prompts resource type is valid")
}

pub fn provider() -> Arc<dyn ResourceProvider> {
    Arc::new(PromptsProvider)
}

pub fn iter(view: &ActiveView) -> impl Iterator<Item = &Prompt> {
    view.modules().flat_map(|(mod_id, _)| {
        view.catalog::<PromptCatalog>(mod_id, &resource_type())
            .into_iter()
            .flat_map(PromptCatalog::iter)
    })
}

pub fn get<'a>(view: &'a ActiveView, key: &ResourceKey) -> Option<&'a Prompt> {
    view.catalog::<PromptCatalog>(&key.mod_id, &key.resource_type)
        .and_then(|catalog| catalog.get(&key.local_id))
}

struct PromptsProvider;

impl ResourceProvider for PromptsProvider {
    fn resource_type(&self) -> ResourceTypeId {
        resource_type()
    }

    fn default_root(&self) -> &'static str {
        ROOT
    }

    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let root = package.resource_dir(ROOT);
        match fs::symlink_metadata(&root) {
            Ok(metadata) if !metadata.is_dir() => ResourceSnapshot::failed(vec![diagnostic(
                package,
                root,
                "prompts root is not a directory",
            )]),
            Ok(_) => match scan_root(package, &root) {
                Ok((catalog, revision)) => loaded(catalog, revision),
                Err(error) => {
                    ResourceSnapshot::failed(vec![diagnostic(package, error.path, error.reason)])
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ResourceSnapshot::absent()
            }
            Err(error) => ResourceSnapshot::failed(vec![diagnostic(
                package,
                root,
                format!("cannot read prompts root: {error}"),
            )]),
        }
    }

    fn owns(&self, relative: &Path) -> bool {
        relative.parent() == Some(Path::new(ROOT)) && is_prompt(relative)
    }
}

fn loaded(catalog: PromptCatalog, revision: String) -> ResourceSnapshot {
    let descriptors = catalog
        .iter()
        .map(|prompt| {
            ResourceDescriptor::new(prompt.key.clone(), prompt.key.local_id.clone(), None)
        })
        .collect();
    ResourceSnapshot::loaded(
        Some(revision),
        descriptors,
        Some(Arc::new(catalog) as Arc<dyn Any + Send + Sync>),
    )
}

fn diagnostic(
    package: &ModPackage,
    path: impl Into<PathBuf>,
    reason: impl Into<String>,
) -> ResourceDiagnostic {
    ResourceDiagnostic::new(package.id().clone(), resource_type(), path, reason)
}

struct ScanError {
    path: PathBuf,
    reason: String,
}

fn scan_root(
    package: &ModPackage,
    root: &Path,
) -> std::result::Result<(PromptCatalog, String), ScanError> {
    let mut prompts = BTreeMap::new();
    let mut digest = Sha256::new();
    let read_dir = fs::read_dir(root).map_err(|error| ScanError {
        path: root.to_path_buf(),
        reason: format!("cannot read prompts directory: {error}"),
    })?;
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| ScanError {
            path: root.to_path_buf(),
            reason: format!("cannot inspect prompts directory: {error}"),
        })?;
        entries.push(entry.path());
    }
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).map_err(|error| ScanError {
            path: path.clone(),
            reason: format!("cannot inspect prompt entry: {error}"),
        })?;
        if !metadata.is_file() || !is_prompt(&path) {
            continue;
        }
        let id = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| ScanError {
                path: path.clone(),
                reason: "invalid UTF-8 prompt file name".into(),
            })?
            .to_owned();
        let content = fs::read_to_string(&path).map_err(|error| ScanError {
            path: path.clone(),
            reason: format!("cannot read prompt file: {error}"),
        })?;
        update_digest(&mut digest, &path, package.root(), &content);
        let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let key = ResourceKey::new(package.id().clone(), resource_type(), id.clone()).map_err(
            |error| ScanError {
                path: path.clone(),
                reason: error.to_string(),
            },
        )?;
        prompts.insert(
            id.clone(),
            Prompt {
                key,
                content,
                path: relative,
            },
        );
    }
    Ok((
        PromptCatalog::new(prompts),
        format!("{:x}", digest.finalize()),
    ))
}

fn update_digest(digest: &mut Sha256, path: &Path, package_root: &Path, content: &str) {
    let relative = path.strip_prefix(package_root).unwrap_or(path);
    let relative = relative.to_string_lossy();
    digest.update((relative.len() as u64).to_le_bytes());
    digest.update(relative.as_bytes());
    digest.update((content.len() as u64).to_le_bytes());
    digest.update(content.as_bytes());
}

fn is_prompt(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return false;
    };
    EXTENSIONS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(extension))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_only_cover_direct_prompt_files() {
        let provider = provider();
        assert!(provider.owns(Path::new("prompts/main.md")));
        assert!(provider.owns(Path::new("prompts/notes.HTML")));
        assert!(!provider.owns(Path::new("prompts/sub/main.md")));
        assert!(!provider.owns(Path::new("main.md")));
        assert!(!provider.owns(Path::new("prompts/main.json")));
    }
}
