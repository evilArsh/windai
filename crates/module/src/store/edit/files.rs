use super::{ModFiles, secrets};
use crate::manifest::{MOD_MANIFEST, MOD_PROMPT_EXTS, Manifest};
use crate::store::{Loaded, read_package};
use crate::{Result, scan};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use utils::dirs::atomic_write;
use utils::name::is_file_component;

pub(super) fn directory(path: &Path) -> Result<()> {
    if !path
        .symlink_metadata()
        .map_err(|e| scan::error(path, e))?
        .is_dir()
    {
        return Err(scan::error(path, "expected a directory, not a link"));
    }
    Ok(())
}

fn regular_path(path: &str) -> bool {
    path.split('/')
        .all(|part| !part.starts_with('.') && !part.contains('\\') && is_file_component(part))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Resource {
    Manifest,
    Provider,
    Text,
}

pub(super) fn resource(manifest: &Manifest, name: &str) -> Option<Resource> {
    if name == MOD_MANIFEST {
        return Some(Resource::Manifest);
    }
    if !regular_path(name) {
        return None;
    }
    let path = Path::new(name);
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let dir = |root: &str| {
        Path::new(root)
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(part) => Some(part),
                _ => None,
            })
            .collect::<PathBuf>()
    };
    let direct = |root: &str| path.parent().is_some_and(|p| p == dir(root));
    if direct(manifest.models.as_str()) && extension.eq_ignore_ascii_case("json") {
        return Some(Resource::Provider);
    }
    if direct(manifest.prompts.as_str())
        && MOD_PROMPT_EXTS
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return Some(Resource::Text);
    }
    if [manifest.skills.as_str(), manifest.mcp.as_str()]
        .iter()
        .any(|root| {
            path.strip_prefix(dir(root))
                .is_ok_and(|child| !child.as_os_str().is_empty())
        })
        && !matches!(
            extension.to_ascii_lowercase().as_str(),
            "env" | "pem" | "key" | "p12" | "pfx"
        )
    {
        return Some(Resource::Text);
    }
    None
}

pub(super) fn read(
    manifest: &Manifest,
    paths: BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for (name, path) in paths {
        let Some(kind) = resource(manifest, &name) else {
            continue;
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if kind == Resource::Text && e.kind() == io::ErrorKind::InvalidData => continue,
            Err(e) => return Err(scan::error(&path, e)),
        };
        files.insert(name, secrets::visible(&path, kind, text)?);
    }
    Ok(files)
}

pub(super) fn revision(
    root: &Path,
    copy: Option<&Path>,
    mut file: impl FnMut(&str, &Path),
) -> Result<String> {
    let mut hash = Sha256::new();
    let mut dirs = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = dirs.pop() {
        directory(&dir)?;
        for path in scan::entries(&dir)? {
            let name = path
                .file_name()
                .and_then(|part| part.to_str())
                .ok_or_else(|| scan::error(&path, "invalid UTF-8 file name"))?;
            let relative = format!("{prefix}{name}");
            let target = copy.map(|base| base.join(&relative));
            let meta = path.symlink_metadata().map_err(|e| scan::error(&path, e))?;
            hash.update((relative.len() as u64).to_be_bytes());
            hash.update(relative.as_bytes());
            if meta.is_dir() {
                hash.update([0]);
                if let Some(target) = target {
                    fs::create_dir(&target).map_err(|e| scan::error(&path, e))?;
                    fs::set_permissions(&target, meta.permissions())
                        .map_err(|e| scan::error(&path, e))?;
                }
                dirs.push((path, format!("{relative}/")));
            } else if meta.is_file() {
                hash.update([1]);
                hash.update(meta.len().to_be_bytes());
                if let Some(target) = target {
                    fs::copy(&path, &target).map_err(|e| scan::error(&path, e))?;
                }
                let mut input = fs::File::open(&path).map_err(|e| scan::error(&path, e))?;
                io::copy(&mut input, &mut hash).map_err(|e| scan::error(&path, e))?;
                file(&relative, &path);
            } else {
                return Err(scan::error(
                    &path,
                    "links and special files cannot be edited",
                ));
            }
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn verify(root: &Path, expected: &str, copy: Option<&Path>) -> Result<()> {
    if revision(root, copy, |_, _| {})? != expected {
        return Err(scan::error(root, "mod revision changed, read it again"));
    }
    Ok(())
}

pub(super) struct Candidate {
    workspace: TempDir,
    target: PathBuf,
    pub next: PathBuf,
    pub changed: Vec<String>,
}

impl Candidate {
    pub fn stage(base: &Path, target: PathBuf, change: &ModFiles) -> Result<Self> {
        if change.files.is_empty() {
            return Err(scan::error(&target, "at least one file is required"));
        }
        fs::create_dir_all(base).map_err(|e| scan::error(base, e))?;
        let workspace = TempDir::new_in(base).map_err(|e| scan::error(base, e))?;
        let next = workspace.path().join("next");
        fs::create_dir(&next).map_err(|e| scan::error(&target, e))?;
        if let Some(expected) = &change.revision {
            verify(&target, expected, Some(&next))?;
            let permissions = fs::metadata(&target)
                .map_err(|e| scan::error(&target, e))?
                .permissions();
            fs::set_permissions(&next, permissions).map_err(|e| scan::error(&target, e))?;
        }
        let path = next.join(MOD_MANIFEST);
        let manifest = match change.files.get(MOD_MANIFEST) {
            Some(text) => Manifest::parse(text)?,
            None => Manifest::parse(
                &fs::read_to_string(&path).map_err(|e| scan::error(Path::new(MOD_MANIFEST), e))?,
            )?,
        };
        if manifest.name != change.name {
            return Err(scan::error(
                Path::new(MOD_MANIFEST),
                "manifest name must match the target mod",
            ));
        }
        let mut names = BTreeSet::new();
        let mut changed = Vec::new();
        for (key, text) in &change.files {
            let path = Path::new(key);
            let kind = resource(&manifest, key).ok_or_else(|| {
                scan::error(
                    path,
                    "expected a relative resource path under the declared directories",
                )
            })?;
            if !names.insert(key.to_lowercase()) {
                return Err(scan::error(path, "ambiguous file names"));
            }
            let dest = next.join(key);
            let parent = dest
                .parent()
                .ok_or_else(|| scan::error(path, "missing parent directory"))?;
            fs::create_dir_all(parent).map_err(|e| scan::error(path, e))?;
            let previous = match fs::read_to_string(&dest) {
                Ok(existing) => Some(existing),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(scan::error(path, error)),
            };
            let Some(contents) = secrets::prepare(path, kind, text, previous.as_deref())? else {
                continue;
            };
            let permissions = previous
                .map(|_| fs::metadata(&dest).map(|meta| meta.permissions()))
                .transpose()
                .map_err(|e| scan::error(path, e))?;
            atomic_write(&dest, contents.as_bytes()).map_err(|e| scan::error(path, e))?;
            if let Some(permissions) = permissions {
                fs::set_permissions(&dest, permissions).map_err(|e| scan::error(path, e))?;
            }
            changed.push(key.clone());
        }
        Ok(Self {
            workspace,
            target,
            next,
            changed,
        })
    }

    pub fn commit(self, expected: Option<&str>) -> Result<Arc<Loaded>> {
        let Self {
            workspace,
            target,
            next,
            changed,
        } = self;
        let parent = target
            .parent()
            .ok_or_else(|| scan::error(&target, "missing installation root"))?;
        fs::create_dir_all(parent).map_err(|e| scan::error(parent, e))?;
        directory(parent)?;
        let backup = workspace.path().join("original");
        if let Some(expected) = expected {
            verify(&target, expected, None)?;
            if changed.is_empty() {
                return read_package(&target);
            }
            fs::rename(&target, &backup).map_err(|e| scan::error(&target, e))?;
        } else if target.symlink_metadata().is_ok() {
            return Err(scan::error(&target, "mod already exists"));
        }
        let error = match fs::rename(&next, &target) {
            Err(error) => scan::error(&target, error),
            Ok(()) => match read_package(&target) {
                Ok(loaded) => return Ok(loaded),
                Err(error) => {
                    if let Err(rollback) = fs::rename(&target, &next) {
                        let recovery = workspace.keep();
                        return Err(scan::error(
                            &recovery,
                            format!(
                                "cannot roll back invalid installation at {}: {rollback}",
                                target.display()
                            ),
                        ));
                    }
                    error
                }
            },
        };
        if expected.is_some()
            && let Err(error) = fs::rename(&backup, &target)
        {
            let recovery = workspace.keep();
            return Err(scan::error(
                &recovery,
                format!("cannot restore the original mod: {error}"),
            ));
        }
        Err(error)
    }
}
