use crate::{Error, Manifest, Result};
use schemars::JsonSchema;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ModPackage {
    pub(crate) root: PathBuf,
    pub(crate) manifest: Manifest,
}

impl ModPackage {
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let root = fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if !root.is_dir() {
            return Err(Error::NotDirectory(root));
        }
        let file = root.join(crate::MOD_MANIFEST);
        if !file.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&file).map_err(|source| Error::Io { path: file, source })?;
        let manifest = Manifest::parse(&text)?;
        Ok(Some(Self { root, manifest }))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn resource_dir(&self, root: &str) -> PathBuf {
        let relative = Path::new(root);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return self.root.clone();
        }
        self.root.join(relative)
    }

    pub fn read_file(&self, relative: impl AsRef<Path>) -> Result<Vec<u8>> {
        let path = self.safe_path(relative.as_ref())?;
        fs::read(&path).map_err(|source| Error::Io { path, source })
    }

    pub fn safe_path(&self, relative: &Path) -> Result<PathBuf> {
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Error::UnsafePath(relative.to_path_buf()));
        }
        Ok(self.root.join(relative))
    }
}
