use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mime_guess::mime;
use mime_guess::mime::Mime;
use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use thiserror::Error;

/// 单个文件的大小上限，100 MiB
pub const MAX_FILE_SIZE: u64 = 100 * 1024 * 1024;

/// 归入文本的 application 子类型
const TEXT_APPLICATION: [&str; 5] = ["json", "xml", "javascript", "ecmascript", "x-sh"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Text,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContent {
    /// 含后缀的文件名
    pub name: String,
    pub kind: FileKind,
    pub mime: String,
    /// 不带 data 头的 base64
    pub base64: String,
}

impl FileContent {
    /// 形如 `data:<mime>;base64,<base64>`
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }

    pub async fn read(path: impl AsRef<Path>) -> Result<Self, FileError> {
        let path = path.as_ref();
        require_absolute(path)?;
        let metadata = tokio::fs::symlink_metadata(path).await?;
        check_metadata(path, &metadata, MAX_FILE_SIZE)?;
        let bytes = tokio::fs::read(path).await?;
        Ok(FileContent::of(loaded(path, bytes, MAX_FILE_SIZE)?))
    }

    /// 同步读取，供同步的请求构造使用
    pub fn read_sync(path: impl AsRef<Path>) -> Result<Self, FileError> {
        Ok(FileContent::of(load_sync(path.as_ref())?))
    }

    fn of(load: Loaded) -> Self {
        FileContent {
            name: load.name,
            kind: kind_of(&load.mime),
            mime: load.mime.to_string(),
            base64: STANDARD.encode(load.bytes),
        }
    }
}

/// 文件原文与名字，供要上传原文的请求使用
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBytes {
    /// 含后缀的文件名
    pub name: String,
    pub bytes: Vec<u8>,
}

impl FileBytes {
    /// 同步读取，供同步的请求构造使用
    pub fn read_sync(path: impl AsRef<Path>) -> Result<Self, FileError> {
        let load = load_sync(path.as_ref())?;
        Ok(FileBytes {
            name: load.name,
            bytes: load.bytes,
        })
    }
}

struct Loaded {
    name: String,
    mime: Mime,
    bytes: Vec<u8>,
}

fn require_absolute(path: &Path) -> Result<(), FileError> {
    if path.is_absolute() {
        return Ok(());
    }
    Err(FileError::NotAbsolute(path.to_path_buf()))
}

fn check_metadata(path: &Path, metadata: &Metadata, limit: u64) -> Result<(), FileError> {
    if metadata.file_type().is_symlink() {
        return Err(FileError::Symlink(path.to_path_buf()));
    }
    if !metadata.is_file() {
        return Err(FileError::NotFile(path.to_path_buf()));
    }
    if metadata.len() > limit {
        return Err(FileError::TooLarge {
            size: metadata.len(),
            limit,
        });
    }
    Ok(())
}

fn load_sync(path: &Path) -> Result<Loaded, FileError> {
    require_absolute(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    check_metadata(path, &metadata, MAX_FILE_SIZE)?;
    let bytes = std::fs::read(path)?;
    loaded(path, bytes, MAX_FILE_SIZE)
}

fn loaded(path: &Path, bytes: Vec<u8>, limit: u64) -> Result<Loaded, FileError> {
    if bytes.len() as u64 > limit {
        return Err(FileError::TooLarge {
            size: bytes.len() as u64,
            limit,
        });
    }

    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| FileError::NoName(path.to_path_buf()))?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();

    Ok(Loaded { name, mime, bytes })
}

fn kind_of(mime: &Mime) -> FileKind {
    if mime.type_() == mime::TEXT || TEXT_APPLICATION.contains(&mime.subtype().as_str()) {
        FileKind::Text
    } else {
        FileKind::Binary
    }
}

#[derive(Debug, Error)]
pub enum FileError {
    #[error("path is not absolute: {}", .0.display())]
    NotAbsolute(PathBuf),
    #[error("path is a symlink: {}", .0.display())]
    Symlink(PathBuf),
    #[error("path is not a regular file: {}", .0.display())]
    NotFile(PathBuf),
    #[error("file name is missing: {}", .0.display())]
    NoName(PathBuf),
    #[error("file too large: {size} bytes, limit {limit} bytes")]
    TooLarge { size: u64, limit: u64 },
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    #[tokio::test]
    async fn rejects_relative_path() {
        let error = FileContent::read(Path::new("readme.md")).await.unwrap_err();

        assert!(matches!(error, FileError::NotAbsolute(_)));
    }

    #[test]
    fn read_sync_rejects_relative_path() {
        let error = FileContent::read_sync(Path::new("readme.md")).unwrap_err();

        assert!(matches!(error, FileError::NotAbsolute(_)));
    }

    #[tokio::test]
    async fn reads_text_with_data_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "note.md", b"# hi");

        let file = FileContent::read(&path).await.unwrap();

        assert_eq!(file.name, "note.md");
        assert_eq!(file.kind, FileKind::Text);
        assert_eq!(file.mime, "text/markdown");
        assert_eq!(file.base64, "IyBoaQ==");
        assert_eq!(file.data_url(), "data:text/markdown;base64,IyBoaQ==");
    }

    #[test]
    fn read_sync_matches_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "note.md", b"# hi");

        let file = FileContent::read_sync(&path).unwrap();

        assert_eq!(file.name, "note.md");
        assert_eq!(file.data_url(), "data:text/markdown;base64,IyBoaQ==");
    }

    #[tokio::test]
    async fn reads_application_json_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "a.json", br#"{"a":1}"#);

        let file = FileContent::read(&path).await.unwrap();

        assert_eq!(file.kind, FileKind::Text);
        assert_eq!(file.mime, "application/json");
    }

    #[tokio::test]
    async fn reads_pdf_as_binary() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "a.pdf", b"%PDF");

        let file = FileContent::read(&path).await.unwrap();

        assert_eq!(file.kind, FileKind::Binary);
        assert_eq!(file.data_url(), "data:application/pdf;base64,JVBERg==");
    }

    #[tokio::test]
    async fn treats_no_extension_as_binary() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "LICENSE", b"MIT");

        let file = FileContent::read(&path).await.unwrap();

        assert_eq!(file.name, "LICENSE");
        assert_eq!(file.kind, FileKind::Binary);
        assert_eq!(file.mime, "application/octet-stream");
    }

    #[tokio::test]
    async fn rejects_directory() {
        let dir = tempfile::tempdir().unwrap();

        let error = FileContent::read(dir.path()).await.unwrap_err();

        assert!(matches!(error, FileError::NotFile(_)));
    }

    #[tokio::test]
    async fn rejects_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.txt");

        let error = FileContent::read(&path).await.unwrap_err();

        assert!(matches!(error, FileError::Io(_)));
    }

    #[test]
    fn rejects_file_over_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "big.txt", b"12345");
        let metadata = std::fs::symlink_metadata(&path).unwrap();

        let error = check_metadata(&path, &metadata, 4).unwrap_err();

        assert!(matches!(error, FileError::TooLarge { size: 5, limit: 4 }));
        assert!(loaded(&path, b"12345".to_vec(), 4).is_err());
    }

    #[test]
    fn file_bytes_keeps_the_name_and_the_raw_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "scan.png", b"\x89PNG");

        let file = FileBytes::read_sync(&path).unwrap();

        assert_eq!(file.name, "scan.png");
        assert_eq!(file.bytes, b"\x89PNG");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = write(dir.path(), "target.txt", b"x");
        let link = dir.path().join("link.txt");
        tokio::fs::symlink(&target, &link).await.unwrap();

        let error = FileContent::read(&link).await.unwrap_err();

        assert!(matches!(error, FileError::Symlink(_)));
    }

    #[cfg(unix)]
    #[test]
    fn read_sync_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = write(dir.path(), "target.txt", b"x");
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let error = FileContent::read_sync(&link).unwrap_err();

        assert!(matches!(error, FileError::Symlink(_)));
    }
}
