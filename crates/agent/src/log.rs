mod fold;

use crate::context::Context;
use crate::error::{CoreError, Result};
pub use fold::fold;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// 会话日志, 同步追加
pub struct Log {
    writer: Option<Box<dyn Write + Send>>,
    path: PathBuf,
}

impl Log {
    /// 以追加方式打开, 失败时退化为内存模式
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let writer: Option<Box<dyn Write + Send>> = match Self::create(&path) {
            Ok(file) => Some(Box::new(file)),
            Err(error) => {
                log::warn!("[log] cannot open {}: {error}", path.display());
                None
            }
        };
        Self { writer, path }
    }

    pub fn memory() -> Self {
        Self {
            writer: None,
            path: PathBuf::new(),
        }
    }

    pub fn with_writer(writer: Box<dyn Write + Send>) -> Self {
        Self {
            writer: Some(writer),
            path: PathBuf::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, context: &Context) -> Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(CoreError::Internal("the session log is not open".into()));
        };
        let mut line =
            serde_json::to_vec(context).map_err(|error| CoreError::Internal(error.to_string()))?;
        line.push(b'\n');
        writer
            .write_all(&line)
            .map_err(|error| CoreError::Internal(error.to_string()))
    }

    pub fn read(path: &Path) -> Vec<Context> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("[log] cannot read {}: {error}", path.display());
                }
                return Vec::new();
            }
        };
        let mut entries = Vec::new();
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    log::warn!("[log] broken line {}: {error}", index + 1);
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(&line) {
                Ok(context) => entries.push(context),
                Err(error) => {
                    log::warn!("[log] broken line {}: {error}", index + 1);
                    break;
                }
            }
        }
        entries
    }

    fn create(path: &Path) -> std::io::Result<File> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        OpenOptions::new().create(true).append(true).open(path)
    }
}
