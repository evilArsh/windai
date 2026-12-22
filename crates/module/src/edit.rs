use crate::{
    Error, MOD_MANIFEST, Manifest, ModPackage, ModuleStore, ResourceRegistry, ResourceStatus,
    Result,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use utils::name::{is_file_component, is_name};

/// Supply all required files for installation or only changed files for an update
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModFiles {
    /// Must match the name in the manifest
    #[serde(deserialize_with = "crate::deserialize_mod_name")]
    pub name: String,
    /// UTF-8 text keyed by slash-separated paths relative to the Mod root
    pub files: BTreeMap<String, String>,
    /// Supply the revision returned by read_mod for updates. Omit it for installation
    pub revision: Option<String>,
}

impl fmt::Debug for ModFiles {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModFiles")
            .field("name", &self.name)
            .field("paths", &self.files.keys())
            .field("revision", &self.revision)
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, JsonSchema)]
pub struct ModPreview {
    pub manifest: Manifest,
    /// Final installation path, including when the Mod has not been installed yet.
    pub target: PathBuf,
    pub files: Vec<String>,
    pub revision: String,
}

struct Staged {
    temp: TempDir,
    candidate: PathBuf,
    expected_revision: Option<String>,
    preview: ModPreview,
}

impl ModuleStore {
    pub fn read_mod(&self, name: &str) -> Result<ModFiles> {
        let _guard = self.lock_writer();
        let root = self.installed_root(name)?;
        let mut files = BTreeMap::new();
        let revision = scan(&root, Some((self.registry(), &mut files)))?;
        Ok(ModFiles {
            name: name.to_owned(),
            files,
            revision: Some(revision),
        })
    }

    pub fn preview_mod(&self, files: &ModFiles) -> Result<ModPreview> {
        let _guard = self.lock_writer();
        Ok(self.stage(files)?.preview)
    }

    pub fn install(&self, files: ModFiles) -> Result<ModPackage> {
        let _guard = self.lock_writer();
        if files.revision.is_some() {
            return Err(Error::InvalidEdit(
                "installation must not include a revision".into(),
            ));
        }
        self.publish_edit(&files)
    }

    pub fn update(&self, files: ModFiles) -> Result<ModPackage> {
        let _guard = self.lock_writer();
        if files.revision.is_none() {
            return Err(Error::InvalidEdit(
                "update requires the revision returned by read_mod".into(),
            ));
        }
        self.publish_edit(&files)
    }

    fn publish_edit(&self, files: &ModFiles) -> Result<ModPackage> {
        let package = commit_staged(self.stage(files)?)?;
        let (modules, diagnostics) = self.discover_modules()?;
        self.publish(modules, diagnostics);
        Ok(package)
    }

    fn installed_root(&self, name: &str) -> Result<PathBuf> {
        let root = self
            .snapshot()
            .module(name)
            .map(|module| module.package().root().to_owned())
            .ok_or_else(|| Error::InvalidEdit(format!("unknown Mod {name}")))?;
        let mods_root = fs::canonicalize(self.dirs().mods_root()).map_err(|source| Error::Io {
            path: self.dirs().mods_root(),
            source,
        })?;
        if root.parent() != Some(mods_root.as_path()) {
            return Err(Error::InvalidEdit(
                "only Mods installed directly under the Mods root can be edited".into(),
            ));
        }
        Ok(root)
    }

    fn stage(&self, files: &ModFiles) -> Result<Staged> {
        let paths = edit_paths(files, self.registry())?;
        let mods_root = self.dirs().mods_root();
        fs::create_dir_all(&mods_root).map_err(|source| Error::Io {
            path: mods_root.clone(),
            source,
        })?;
        let parent = fs::canonicalize(&mods_root).map_err(|source| Error::Io {
            path: mods_root,
            source,
        })?;
        let target = parent.join(&files.name);
        let temp = TempDir::new_in(&parent).map_err(|source| Error::Io {
            path: parent,
            source,
        })?;
        let candidate = temp.path().join("next");
        if let Some(expected) = &files.revision {
            let root = self.installed_root(&files.name)?;
            if root != target {
                return Err(Error::InvalidEdit(
                    "installed path does not match Mod name".into(),
                ));
            }
            copy_tree(&root, &candidate, &paths)?;
            check_revision(&candidate, expected)?;
        } else if target.try_exists().map_err(|source| Error::Io {
            path: target.clone(),
            source,
        })? {
            return Err(Error::InvalidEdit(format!(
                "Mod {} is already installed",
                files.name
            )));
        }
        let mut written = Vec::new();
        for (relative, text) in &files.files {
            let destination = candidate.join(relative);
            match fs::read(&destination) {
                Ok(old) if old == text.as_bytes() => continue,
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(source) => {
                    return Err(Error::Io {
                        path: destination,
                        source,
                    });
                }
            }
            if let Some(dir) = destination.parent() {
                fs::create_dir_all(dir).map_err(|source| Error::Io {
                    path: dir.to_owned(),
                    source,
                })?;
            }
            fs::write(&destination, text).map_err(|source| Error::Io {
                path: destination,
                source,
            })?;
            written.push(relative.to_owned());
        }
        let package = ModPackage::open(&candidate)?
            .ok_or_else(|| Error::Manifest(format!("candidate is missing {MOD_MANIFEST}")))?;
        if package.name() != files.name {
            return Err(Error::Manifest(format!(
                "candidate manifest name does not match requested name {}",
                files.name
            )));
        }
        for provider in self.registry().iter() {
            let load = provider.load(&package);
            if load.status() == ResourceStatus::Failed {
                return Err(Error::ResourceRejected(provider.resource_type().to_owned()));
            }
        }
        let revision = scan(&candidate, None)?;
        Ok(Staged {
            temp,
            candidate,
            expected_revision: files.revision.clone(),
            preview: ModPreview {
                manifest: package.manifest,
                target,
                files: written,
                revision,
            },
        })
    }
}

fn edit_paths<'a>(
    files: &'a ModFiles,
    registry: &ResourceRegistry,
) -> Result<BTreeMap<String, &'a str>> {
    if !is_name(&files.name) {
        return Err(Error::InvalidModName);
    }
    if files.files.is_empty() {
        return Err(Error::InvalidEdit(
            "an edit must contain at least one file".into(),
        ));
    }
    let mut paths = BTreeMap::new();
    for key in files.files.keys() {
        let path = Path::new(key);
        if !key.split('/').all(is_file_component) {
            return Err(Error::UnsafePath(path.to_owned()));
        }
        if !registry.editable(path) {
            return Err(Error::InvalidEdit(format!(
                "no provider allows editing {key}"
            )));
        }
        if paths
            .insert(key.to_ascii_lowercase(), key.as_str())
            .is_some()
        {
            return Err(Error::InvalidEdit(format!("ambiguous file path {key}")));
        }
    }
    Ok(paths)
}

fn portable_path(path: &Path) -> Result<String> {
    path.iter()
        .map(|part| {
            part.to_str()
                .ok_or_else(|| Error::UnsafePath(path.to_owned()))
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

fn walk(root: &Path, mut visit: impl FnMut(&Path, fs::FileType) -> Result<()>) -> Result<()> {
    let mut directories = vec![PathBuf::new()];
    while let Some(relative) = directories.pop() {
        let dir = if relative.as_os_str().is_empty() {
            root.to_owned()
        } else {
            root.join(&relative)
        };
        let io = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        if !fs::symlink_metadata(&dir).map_err(io)?.is_dir() {
            return Err(Error::UnsafePath(dir));
        }
        let mut entries = fs::read_dir(&dir)
            .map_err(io)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io)?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = relative.join(entry.file_name());
            let kind = entry.file_type().map_err(io)?;
            if kind.is_dir() {
                directories.push(path.clone());
            } else if !kind.is_file() {
                return Err(Error::UnsafePath(entry.path()));
            }
            visit(&path, kind)?;
        }
    }
    Ok(())
}

fn copy_tree(root: &Path, dest: &Path, edits: &BTreeMap<String, &str>) -> Result<()> {
    fs::create_dir(dest).map_err(|source| Error::Io {
        path: dest.into(),
        source,
    })?;
    walk(root, |relative, kind| {
        let path = dest.join(relative);
        if kind.is_dir() {
            fs::create_dir(&path).map_err(|source| Error::Io { path, source })?;
        } else {
            if let Ok(key) = portable_path(relative)
                && let Some(edit) = edits.get(&key.to_ascii_lowercase())
                && *edit != key
            {
                return Err(Error::InvalidEdit(format!("ambiguous file path {edit}")));
            }
            fs::copy(root.join(relative), &path).map_err(|source| Error::Io { path, source })?;
        }
        Ok(())
    })
}

fn scan(
    root: &Path,
    mut collect: Option<(&ResourceRegistry, &mut BTreeMap<String, String>)>,
) -> Result<String> {
    let mut digest = Sha256::new();
    walk(root, |relative, kind| {
        if kind.is_dir() {
            return Ok(());
        }
        let path = root.join(relative);
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        let name = relative.as_os_str().as_encoded_bytes();
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name);
        if let Some((registry, files)) = &mut collect
            && registry.editable(relative)
        {
            let key = portable_path(relative)?;
            let text = fs::read_to_string(&path).map_err(io)?;
            digest.update((text.len() as u64).to_le_bytes());
            digest.update(text.as_bytes());
            files.insert(key, text);
        } else {
            let mut file = fs::File::open(&path).map_err(io)?;
            digest.update(file.metadata().map_err(io)?.len().to_le_bytes());
            std::io::copy(&mut file, &mut digest).map_err(io)?;
        }
        Ok(())
    })?;
    Ok(format!("{:x}", digest.finalize()))
}

fn check_revision(root: &Path, expected: &str) -> Result<()> {
    let actual = scan(root, None)?;
    if expected != actual {
        return Err(Error::StaleRevision {
            expected: expected.into(),
            actual,
        });
    }
    Ok(())
}

fn commit_staged(staged: Staged) -> Result<ModPackage> {
    let ModPreview {
        manifest,
        target,
        files,
        ..
    } = staged.preview;
    let backup = staged.temp.path().join("original");
    if let Some(expected) = &staged.expected_revision {
        check_revision(&target, expected)?;
        if files.is_empty() {
            return Ok(ModPackage {
                root: target,
                manifest,
            });
        }
        fs::rename(&target, &backup).map_err(|source| Error::Io {
            path: target.clone(),
            source,
        })?;
    }
    if let Err(source) = fs::rename(&staged.candidate, &target) {
        if staged.expected_revision.is_some()
            && let Err(restore) = fs::rename(&backup, &target)
        {
            let _ = staged.temp.keep();
            return Err(Error::Io {
                path: backup,
                source: restore,
            });
        }
        return Err(Error::Io {
            path: target,
            source,
        });
    }
    Ok(ModPackage {
        root: target,
        manifest,
    })
}
