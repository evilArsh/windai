mod fold;

use crate::context::Context;
use crate::error::{CoreError, Result};
pub use fold::fold;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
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
        Self::iter(path).collect()
    }

    pub fn iter(path: &Path) -> impl Iterator<Item = Context> + use<> {
        let file = File::open(path).inspect_err(|error| {
            if error.kind() != ErrorKind::NotFound {
                log::warn!("[log] cannot read {}: {error}", path.display());
            }
        });
        file.into_iter()
            .flat_map(|file| BufReader::new(file).split(b'\n'))
            .enumerate()
            .map_while(|(index, line)| match line {
                Ok(line) => Some((index + 1, line)),
                Err(error) => {
                    log::warn!("[log] broken line {}: {error}", index + 1);
                    None
                }
            })
            .filter(|(_, line)| !line.iter().all(u8::is_ascii_whitespace))
            .filter_map(|(number, line)| {
                serde_json::from_slice(&line)
                    .inspect_err(|error| log::warn!("[log] broken line {number}: {error}"))
                    .ok()
            })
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

#[cfg(test)]
mod tests {
    use super::Log;
    use crate::context::{Context, Kind, TurnId};
    use std::fs::File;
    use std::io::{self, Write};

    struct FailAfterPrefix {
        file: File,
        remaining: Option<usize>,
    }

    impl Write for FailAfterPrefix {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            match &mut self.remaining {
                Some(0) => {
                    self.remaining = None;
                    Err(io::Error::other("partial write"))
                }
                Some(remaining) => {
                    let written = self.file.write(&bytes[..bytes.len().min(*remaining)])?;
                    *remaining -= written;
                    Ok(written)
                }
                None => self.file.write(bytes),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    #[test]
    fn append_after_a_partial_write_recovers_on_the_same_writer() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut log = Log::with_writer(Box::new(FailAfterPrefix {
            file: file.reopen().unwrap(),
            remaining: Some(6),
        }));
        let failed = Context::new(
            1,
            TurnId::generate(),
            Kind::Spawn {
                parent: None,
                data: None,
            },
        );
        assert!(log.append(&failed).is_err());
        assert_eq!(file.as_file().metadata().unwrap().len(), 6);

        let next = Context::new(
            1,
            failed.turn_id,
            Kind::Fault {
                error: "next".into(),
            },
        );
        log.append(&next).unwrap();
        let entries = Log::read(file.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, next.id);
    }
}
