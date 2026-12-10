mod fold;

use crate::context::Context;
use crate::error::{CoreError, Result};
pub use fold::fold;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Session log, appended synchronously
pub struct Log {
    writer: Option<Box<dyn Write + Send>>,
    path: PathBuf,
    needs_separator: bool,
}

impl Log {
    /// Opened in append mode, falls back to memory mode on failure
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let writer: Option<Box<dyn Write + Send>> = match Self::create(&path) {
            Ok(file) => Some(Box::new(file)),
            Err(error) => {
                log::warn!("[log] cannot open {}: {error}", path.display());
                None
            }
        };
        let needs_separator = writer.is_some()
            && path.metadata().is_ok_and(|file| file.len() > 0)
            && !Self::ends_with_newline(&path).unwrap_or(false);
        Self {
            writer,
            path,
            needs_separator,
        }
    }

    pub fn memory() -> Self {
        Self {
            writer: None,
            path: PathBuf::new(),
            needs_separator: false,
        }
    }

    pub fn with_writer(writer: Box<dyn Write + Send>) -> Self {
        Self {
            writer: Some(writer),
            path: PathBuf::new(),
            needs_separator: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, context: &Context) -> Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(CoreError::Internal("the session log is not open".into()));
        };
        let mut line = Vec::new();
        if self.needs_separator {
            line.push(b'\n');
        }
        serde_json::to_writer(&mut line, context)
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        line.push(b'\n');
        let result = writer.write_all(&line);
        self.needs_separator = result.is_err();
        result.map_err(|error| CoreError::Internal(error.to_string()))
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
        for (index, line) in BufReader::new(file).split(b'\n').enumerate() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    log::warn!("[log] broken line {}: {error}", index + 1);
                    break;
                }
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(context) => entries.push(context),
                Err(error) => {
                    log::warn!("[log] broken line {}: {error}", index + 1);
                }
            }
        }
        entries
    }

    fn ends_with_newline(path: &Path) -> std::io::Result<bool> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        Ok(last == *b"\n")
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
