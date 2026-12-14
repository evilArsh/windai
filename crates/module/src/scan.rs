use super::{ModError, Result};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Scanned paths, including resource directories that do not yet exist
#[derive(Default, Debug)]
pub(crate) struct Inputs(Vec<(PathBuf, Option<Stamp>)>);

#[derive(Debug, PartialEq)]
struct Stamp {
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn new(meta: &Metadata) -> Self {
        Self {
            dir: meta.is_dir(),
            size: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

impl Inputs {
    pub fn track(&mut self, path: &Path) -> Result<Option<Metadata>> {
        let meta = metadata(path)?;
        self.0
            .push((path.to_owned(), meta.as_ref().map(Stamp::new)));
        Ok(meta)
    }

    pub fn unchanged(&self) -> bool {
        self.0
            .iter()
            .all(|(path, old)| match (old, metadata(path)) {
                (None, Ok(None)) => true,
                (Some(old), Ok(Some(meta))) => old.modified.is_some() && old == &Stamp::new(&meta),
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
) -> Result<Vec<PathBuf>> {
    if inputs.track(dir)?.is_none() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for path in entries(dir)? {
        if matches(&path) && inputs.track(&path)?.is_some_and(|meta| meta.is_file()) {
            files.push(path);
        }
    }
    Ok(files)
}

pub fn xml(path: &Path, text: &str) -> Result<()> {
    if let Some(c) = text.chars().find(|c| !matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')) {
        return Err(error(path,format!("invalid XML character U+{:04X}",u32::from(c))));
    }
    Ok(())
}
