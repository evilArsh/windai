use super::{ModError, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, FileType, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Scanned paths, including resource directories that do not yet exist
#[derive(Default, Debug)]
pub(crate) struct Inputs(Vec<(PathBuf, Option<Stamp>)>);

#[derive(Debug)]
struct Stamp {
    kind: FileType,
    size: u64,
    modified: Option<SystemTime>,
    digest: Option<[u8; 32]>,
}

impl Stamp {
    fn new(meta: &Metadata) -> Self {
        Self {
            kind: meta.file_type(),
            size: meta.len(),
            modified: meta.modified().ok(),
            digest: None,
        }
    }

    fn read(&mut self, path: &Path) -> Result<String> {
        if !self.kind.is_file() {
            return Err(error(path, "expected a regular file"));
        }
        let text = fs::read_to_string(path).map_err(|e| error(path, e))?;
        self.digest = Some(Sha256::digest(text.as_bytes()).into());
        Ok(text)
    }

    fn matches(&self, path: &Path, meta: &Metadata) -> bool {
        self.kind == meta.file_type()
            && self.size == meta.len()
            && self
                .modified
                .is_some_and(|time| meta.modified().ok() == Some(time))
            && self.digest.is_none_or(|digest| {
                fs::read(path).is_ok_and(|bytes| Sha256::digest(bytes)[..] == digest)
            })
    }
}

impl Inputs {
    fn track(&mut self, path: &Path) -> Result<Option<&mut Stamp>> {
        let meta = metadata(path)?;
        let entry = self
            .0
            .push_mut((path.to_owned(), meta.as_ref().map(Stamp::new)));
        Ok(entry.1.as_mut())
    }

    pub fn read(&mut self, path: &Path) -> Result<Option<String>> {
        self.track(path)?.map(|stamp| stamp.read(path)).transpose()
    }

    pub fn directory(&mut self, path: &Path) -> Result<bool> {
        match self.track(path)? {
            None => Ok(false),
            Some(stamp) if stamp.kind.is_dir() => Ok(true),
            Some(_) => Err(error(path, "expected a directory")),
        }
    }

    pub fn unchanged(&self) -> bool {
        self.0
            .iter()
            .all(|(path, old)| match (old, metadata(path)) {
                (None, Ok(None)) => true,
                (Some(old), Ok(Some(meta))) => old.matches(path, &meta),
                _ => false,
            })
    }
}

pub fn error(path: &Path, reason: impl ToString) -> ModError {
    ModError::Resource {
        path: path.display().to_string(),
        reason: reason.to_string(),
    }
}

pub fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => fs::metadata(path).map(Some).map_err(|e| error(path, e)),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(error(path, e)),
    }
}

pub fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)
        .map_err(|e| error(dir, e))?
        .map(|item| item.map(|entry| entry.path()).map_err(|e| error(dir, e)))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

pub fn files(
    dir: &Path,
    inputs: &mut Inputs,
    matches: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(&Path, String) -> Result<()>,
) -> Result<()> {
    if !inputs.directory(dir)? {
        return Ok(());
    }
    for path in entries(dir)? {
        if matches(&path)
            && let Some(stamp) = inputs.track(&path)?
            && stamp.kind.is_file()
        {
            visit(&path, stamp.read(&path)?)?;
        }
    }
    Ok(())
}

pub fn xml(path: &Path, text: &str) -> Result<()> {
    if let Some(c) = text.chars().find(|c| !matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')) {
        return Err(error(path,format!("invalid XML character U+{:04X}",u32::from(c))));
    }
    Ok(())
}
