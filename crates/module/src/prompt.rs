use super::manifest::MOD_PROMPT_EXTS;
use super::{Result, scan};
use std::ffi::OsStr;
use std::path::Path;

#[derive(Debug)]
pub struct PromptMeta {
    pub id: String,
    pub content: String,
}

pub(crate) fn scan(root: &Path, inputs: &mut scan::Inputs) -> Result<Vec<PromptMeta>> {
    let mut prompts = Vec::new();
    scan::files(root, inputs, is_prompt, |path, content| {
        let id = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| scan::error(path, "invalid UTF-8 file name"))?;
        scan::xml(path, id)?;
        scan::xml(path, &content)?;
        prompts.push(PromptMeta {
            id: id.to_owned(),
            content,
        });
        Ok(())
    })?;
    Ok(prompts)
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
    fn prompts_are_ordered_by_file_name() {
        let tmp = TempDir::new().expect("create a temp dir");
        write(&tmp, "b.md", "second");
        write(&tmp, "a.txt", "first");

        let prompts = scan(tmp.path(), &mut Default::default()).expect("scan prompts");
        let contents: Vec<&str> = prompts
            .iter()
            .map(|prompt| prompt.content.as_str())
            .collect();
        assert_eq!(contents, ["first", "second"]);
        assert_eq!(prompts[0].id, "a.txt");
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
