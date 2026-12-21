use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const READ_LIMIT_MAX: u64 = 1024 * 1024;
const SCAN_LIMIT: usize = 2000;

#[derive(Serialize)]
pub(super) struct ReadResult {
    path: PathBuf,
    size: u64,
    binary: bool,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
}

#[derive(Serialize)]
pub(super) struct WriteResult {
    path: PathBuf,
    bytes: usize,
}

#[derive(Serialize)]
pub(super) struct ScanResult {
    root: PathBuf,
    entries: Vec<ScanEntry>,
    truncated: bool,
}

#[derive(Serialize)]
struct ScanEntry {
    path: String,
    kind: EntryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum EntryKind {
    File,
    Dir,
    Symlink,
}

fn require_absolute(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::new(ErrorKind::InvalidInput, "path must be absolute"));
    }
    Ok(())
}

fn io_error(path: &Path, error: Error) -> Error {
    Error::new(error.kind(), format!("{}: {error}", path.display()))
}

pub(super) fn read(path: PathBuf, offset: u64, limit: Option<u64>) -> Result<ReadResult> {
    require_absolute(&path)?;
    let limit = limit.unwrap_or(READ_LIMIT_MAX).min(READ_LIMIT_MAX);
    if limit == 0 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "limit must be positive",
        ));
    }
    let mut file = File::open(&path).map_err(|error| io_error(&path, error))?;
    let meta = file.metadata().map_err(|error| io_error(&path, error))?;
    if meta.is_dir() {
        return Err(io_error(&path, ErrorKind::IsADirectory.into()));
    }
    let size = meta.len();
    let offset = offset.min(size);
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| io_error(&path, error))?;
    let mut buffer = Vec::new();
    file.take(limit)
        .read_to_end(&mut buffer)
        .map_err(|error| io_error(&path, error))?;
    let truncated = offset.saturating_add(buffer.len() as u64) < size;
    let content = if buffer.contains(&0) {
        None
    } else {
        String::from_utf8(buffer).ok()
    };
    Ok(ReadResult {
        path,
        size,
        binary: content.is_none(),
        truncated,
        content,
    })
}

pub(super) fn write(path: PathBuf, data: &str, append: bool) -> Result<WriteResult> {
    require_absolute(&path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(&path)
        .map_err(|error| io_error(&path, error))?;
    file.write_all(data.as_bytes())
        .map_err(|error| io_error(&path, error))?;
    Ok(WriteResult {
        path,
        bytes: data.len(),
    })
}

pub(super) fn scan(
    root: PathBuf,
    max_depth: Option<u32>,
    limit: Option<usize>,
) -> Result<ScanResult> {
    require_absolute(&root)?;
    let limit = limit.unwrap_or(SCAN_LIMIT);
    if limit == 0 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "limit must be positive",
        ));
    }
    let mut entries = Vec::new();
    let truncated = walk(
        &root,
        &root,
        max_depth.unwrap_or(u32::MAX),
        limit,
        &mut entries,
    )?;
    Ok(ScanResult {
        root,
        entries,
        truncated,
    })
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: u32,
    limit: usize,
    entries: &mut Vec<ScanEntry>,
) -> Result<bool> {
    let mut items: Vec<_> = fs::read_dir(dir)
        .map_err(|error| io_error(dir, error))?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| Some((entry.path(), entry.file_type().ok()?)))
        .collect();
    items.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, kind) in items {
        if entries.len() == limit {
            return Ok(true);
        }
        let (entry_kind, size) = if kind.is_symlink() {
            (EntryKind::Symlink, None)
        } else if kind.is_dir() {
            (EntryKind::Dir, None)
        } else {
            let size = fs::metadata(&path)
                .map_err(|error| io_error(&path, error))?
                .len();
            (EntryKind::File, Some(size))
        };
        let relative = path.strip_prefix(root).unwrap_or(&path);
        entries.push(ScanEntry {
            path: relative.to_string_lossy().into_owned(),
            kind: entry_kind,
            size,
        });
        if kind.is_dir() && depth > 0 && walk(root, &path, depth - 1, limit, entries)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{EntryKind, read, scan, write};
    use tempfile::tempdir;

    #[test]
    fn byte_ranges_and_appends_use_the_same_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/data");
        write(path.clone(), "abc", false).unwrap();
        assert_eq!(write(path.clone(), "你", true).unwrap().bytes, 3);
        let partial = read(path.clone(), 1, Some(2)).unwrap();
        assert_eq!(partial.content.as_deref(), Some("bc"));
        assert!(partial.truncated);
        let tail = read(path, 3, None).unwrap();
        assert_eq!(tail.content.as_deref(), Some("你"));
        assert!(!tail.truncated);
    }

    #[test]
    fn a_depth_limit_does_not_count_as_truncation() {
        let dir = tempdir().unwrap();
        let path = dir.path().to_owned();
        write(path.join("nested/data"), "abc", false).unwrap();
        let children = scan(path.clone(), Some(0), Some(1)).unwrap();
        assert_eq!(children.entries.len(), 1);
        assert_eq!(children.entries[0].kind, EntryKind::Dir);
        assert!(!children.truncated);
        assert!(scan(path, None, Some(1)).unwrap().truncated);
    }
}
