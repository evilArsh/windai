mod catalog;

pub use catalog::{Skill, SkillCatalog};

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
use yaml_rust2::{Yaml, YamlLoader};

const ROOT: &str = "skills";
pub const SKILL_FILE: &str = "SKILL.md";
const NAME_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 1024;

pub fn resource_type() -> ResourceTypeId {
    ResourceTypeId::new(ROOT).expect("the built-in skills resource type is valid")
}

pub fn provider() -> Arc<dyn ResourceProvider> {
    Arc::new(SkillsProvider)
}

pub fn iter(view: &ActiveView) -> impl Iterator<Item = &Skill> {
    view.modules().flat_map(|(mod_id, _)| {
        view.catalog::<SkillCatalog>(mod_id, &resource_type())
            .into_iter()
            .flat_map(SkillCatalog::iter)
    })
}

pub fn get<'a>(view: &'a ActiveView, key: &ResourceKey) -> Option<&'a Skill> {
    view.catalog::<SkillCatalog>(&key.mod_id, &key.resource_type)
        .and_then(|catalog| catalog.get(&key.local_id))
}

struct SkillsProvider;

impl ResourceProvider for SkillsProvider {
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
                "skills root is not a directory",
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
                format!("cannot read skills root: {error}"),
            )]),
        }
    }

    fn owns(&self, relative: &Path) -> bool {
        let Ok(within_root) = relative.strip_prefix(Path::new(ROOT)) else {
            return false;
        };
        within_root
            .file_name()
            .is_some_and(|name| name == SKILL_FILE)
            && within_root
                .parent()
                .is_some_and(|parent| !parent.as_os_str().is_empty())
    }
}

fn loaded(catalog: SkillCatalog, revision: String) -> ResourceSnapshot {
    let descriptors = catalog
        .iter()
        .map(|skill| {
            ResourceDescriptor::new(
                skill.key.clone(),
                skill.key.local_id.clone(),
                Some(skill.description.clone()),
            )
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
) -> std::result::Result<(SkillCatalog, String), ScanError> {
    let mut skills = BTreeMap::new();
    let mut digest = Sha256::new();
    walk(package, root, root, &mut skills, &mut digest)?;
    Ok((
        SkillCatalog::new(skills),
        format!("{:x}", digest.finalize()),
    ))
}

fn walk(
    package: &ModPackage,
    root: &Path,
    dir: &Path,
    skills: &mut BTreeMap<String, Skill>,
    digest: &mut Sha256,
) -> std::result::Result<(), ScanError> {
    let skill_file = dir.join(SKILL_FILE);
    match fs::symlink_metadata(&skill_file) {
        Ok(metadata) if metadata.is_file() => {
            let text = fs::read_to_string(&skill_file).map_err(|error| ScanError {
                path: skill_file.clone(),
                reason: format!("cannot read skill file: {error}"),
            })?;
            update_digest(digest, &skill_file, package.root(), &text);
            let (name, description) = parse_frontmatter(&skill_file, &text)?;
            if skills.contains_key(&name) {
                return Err(ScanError {
                    path: skill_file,
                    reason: format!("duplicate skill id `{name}`"),
                });
            }
            let relative = skill_file
                .strip_prefix(root)
                .unwrap_or(&skill_file)
                .to_path_buf();
            let key = ResourceKey::new(package.id().clone(), resource_type(), name.clone())
                .map_err(|error| ScanError {
                    path: skill_file.clone(),
                    reason: error.to_string(),
                })?;
            skills.insert(
                name.clone(),
                Skill {
                    key,
                    description,
                    path: relative,
                },
            );
            return Ok(());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ScanError {
                path: skill_file,
                reason: format!("cannot inspect skill file: {error}"),
            });
        }
    }

    let mut entries = Vec::new();
    let read_dir = fs::read_dir(dir).map_err(|error| ScanError {
        path: dir.to_path_buf(),
        reason: format!("cannot read skills directory: {error}"),
    })?;
    for entry in read_dir {
        let entry = entry.map_err(|error| ScanError {
            path: dir.to_path_buf(),
            reason: format!("cannot inspect skills directory: {error}"),
        })?;
        entries.push(entry.path());
    }
    entries.sort();
    for entry in entries {
        if fs::symlink_metadata(&entry)
            .map_err(|error| ScanError {
                path: entry.clone(),
                reason: format!("cannot inspect skill entry: {error}"),
            })?
            .is_dir()
        {
            walk(package, root, &entry, skills, digest)?;
        }
    }
    Ok(())
}

fn update_digest(digest: &mut Sha256, path: &Path, package_root: &Path, content: &str) {
    let relative = path.strip_prefix(package_root).unwrap_or(path);
    let relative = relative.to_string_lossy();
    digest.update((relative.len() as u64).to_le_bytes());
    digest.update(relative.as_bytes());
    digest.update((content.len() as u64).to_le_bytes());
    digest.update(content.as_bytes());
}

fn parse_frontmatter(
    path: &Path,
    content: &str,
) -> std::result::Result<(String, String), ScanError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(ScanError {
            path: path.to_path_buf(),
            reason: "frontmatter block not found or malformed".into(),
        });
    }
    let mut frontmatter = String::new();
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        frontmatter.push_str(line);
        frontmatter.push('\n');
    }
    if !closed {
        return Err(ScanError {
            path: path.to_path_buf(),
            reason: "frontmatter block not found or malformed".into(),
        });
    }
    let docs = YamlLoader::load_from_str(&frontmatter).map_err(|error| ScanError {
        path: path.to_path_buf(),
        reason: format!("invalid YAML frontmatter: {error}"),
    })?;
    let fields = docs
        .first()
        .and_then(Yaml::as_hash)
        .ok_or_else(|| ScanError {
            path: path.to_path_buf(),
            reason: "expected a YAML mapping in the frontmatter".into(),
        })?;
    let required = |key: &str, limit: usize| {
        fields
            .get(&Yaml::String(key.to_owned()))
            .and_then(Yaml::as_str)
            .filter(|value| !value.is_empty())
            .map(|value| value.chars().take(limit).collect::<String>())
            .ok_or_else(|| ScanError {
                path: path.to_path_buf(),
                reason: format!("missing required field `{key}`"),
            })
    };
    Ok((
        required("name", NAME_MAX)?,
        required("description", DESCRIPTION_MAX)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_only_cover_nested_skill_files() {
        let provider = provider();
        assert!(provider.owns(Path::new("skills/alpha/SKILL.md")));
        assert!(provider.owns(Path::new("skills/group/alpha/SKILL.md")));
        assert!(!provider.owns(Path::new("skills/SKILL.md")));
        assert!(!provider.owns(Path::new("unrelated/SKILL.md")));
        assert!(!provider.owns(Path::new("SKILL.md")));
    }
}
