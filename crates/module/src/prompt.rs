use crate::manifest::MOD_PROMPT_EXTS;
use crate::stamp::FileStamp;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 一个提示词文件及其内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptMeta {
    /// 提示词文件的绝对路径
    pub path: String,
    pub content: String,
    pub stamp: FileStamp,
}

pub(crate) fn scan(root: &Path) -> Vec<PromptMeta> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::warn!(
                "cannot read the prompt directory {}: {error}",
                root.display()
            );
            return Vec::new();
        }
    };

    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.is_file() && is_prompt(&path) {
                    files.push(path);
                }
            }
            Err(error) => log::warn!(
                "cannot read the prompt directory {}: {error}",
                root.display()
            ),
        }
    }
    files.sort();

    files
        .into_iter()
        .filter_map(|path| match from_file(&path) {
            Ok(meta) => Some(meta),
            Err(error) => {
                log::warn!("cannot read the prompt at {}: {error}", path.display());
                None
            }
        })
        .collect()
}

fn from_file(path: &Path) -> std::io::Result<PromptMeta> {
    let metadata = fs::metadata(path)?;
    let bytes = fs::read(path)?;
    // 内容与标记出自同一次读，避免注入的内容和记录的标记来自不同版本
    let stamp = FileStamp::of_bytes(&bytes, &metadata);
    let content = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    Ok(PromptMeta {
        path: fs::canonicalize(path)?.to_string_lossy().into_owned(),
        content,
        stamp,
    })
}

fn is_prompt(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| {
        MOD_PROMPT_EXTS
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(extension))
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::scan;

    fn write(tmp: &TempDir, name: &str, content: &str) {
        let path = tmp.path().join(name);
        fs::create_dir_all(path.parent().expect("get the parent")).expect("create the parent dir");
        fs::write(path, content).expect("write the prompt file");
    }

    #[test]
    fn prompts_carry_their_content_and_absolute_file_path() {
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp, "b.md", "second");
        write(&tmp, "a.txt", "first");

        let prompts = scan(tmp.path());
        let contents: Vec<&str> = prompts
            .iter()
            .map(|prompt| prompt.content.as_str())
            .collect();
        assert_eq!(contents, ["first", "second"]);
        assert_eq!(
            prompts[0].path,
            fs::canonicalize(tmp.path().join("a.txt"))
                .expect("canonicalize the prompt file")
                .to_string_lossy()
        );
    }

    #[test]
    fn only_files_with_an_allowed_extension_are_read() {
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp, "keep.md", "markdown");
        write(&tmp, "keep.MD", "uppercase");
        write(&tmp, "skip.json", "json");
        write(&tmp, "nested/deep.md", "nested");
        fs::create_dir_all(tmp.path().join("deep.md"))
            .expect("create a directory named like a file");

        let contents: Vec<String> = scan(tmp.path())
            .into_iter()
            .map(|prompt| prompt.content)
            .collect();
        assert_eq!(contents, ["uppercase", "markdown"]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_skipped() {
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp, "good.md", "text");
        fs::write(tmp.path().join("bad.md"), [0xff, 0xfe]).expect("write the invalid utf-8 file");

        let contents: Vec<String> = scan(tmp.path())
            .into_iter()
            .map(|prompt| prompt.content)
            .collect();
        assert_eq!(contents, ["text"]);
    }

    #[test]
    fn a_missing_root_scans_to_nothing() {
        assert!(scan(Path::new("no-such-prompt-root")).is_empty());
    }
}
