use super::{Result, scan};
use crate::manifest::MOD_PROMPT_EXTS;
use crate::stamp::FileStamp;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

/// 一个提示词文件及其内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptMeta {
    pub id: String,
    /// 提示词文件的绝对路径
    pub path: String,
    pub content: String,
    pub stamp: FileStamp,
}

pub(crate) fn scan(root: &Path, inputs: &mut scan::Inputs) -> Result<Vec<PromptMeta>> {
    scan::files(root, inputs, is_prompt)?
        .into_iter()
        .map(|path| {
            let meta = from_file(&path).map_err(|e| scan::error(&path, e))?;
            scan::xml(&path, &meta.id)?;
            scan::xml(&path, &meta.content)?;
            Ok(meta)
        })
        .collect()
}

fn from_file(path: &Path) -> io::Result<PromptMeta> {
    let metadata = fs::metadata(path)?;
    let bytes = fs::read(path)?;
    // 内容与标记出自同一次读，避免注入的内容和记录的标记来自不同版本
    let stamp = FileStamp::of_bytes(&bytes, &metadata);
    let content = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok(PromptMeta {
        id: path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("invalid UTF-8 file name"))?
            .to_owned(),
        path: fs::canonicalize(path)?
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other("invalid UTF-8 path"))?,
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

        let prompts = scan(tmp.path(), &mut Default::default()).expect("scan prompts");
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
        write(&tmp, "also.MD", "uppercase");
        write(&tmp, "skip.json", "json");
        write(&tmp, "nested/deep.md", "nested");
        fs::create_dir_all(tmp.path().join("deep.md"))
            .expect("create a directory named like a file");

        let contents: Vec<String> = scan(tmp.path(), &mut Default::default())
            .expect("scan prompts")
            .into_iter()
            .map(|prompt| prompt.content)
            .collect();
        assert_eq!(contents, ["uppercase", "markdown"]);
    }

    #[test]
    fn a_file_that_cannot_be_read_fails_the_scan() {
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp, "good.md", "text");
        fs::write(tmp.path().join("bad.md"), [0xff, 0xfe]).expect("write the invalid utf-8 file");

        assert!(scan(tmp.path(), &mut Default::default()).is_err());
    }

    #[test]
    fn a_missing_root_scans_to_nothing() {
        assert!(
            scan(Path::new("no-such-prompt-root"), &mut Default::default())
                .expect("missing directory")
                .is_empty()
        );
    }
}
