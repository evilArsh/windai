use super::{Result, scan};
use std::fs;
use std::path::Path;
use yaml_rust2::{Yaml, YamlLoader};

const SKILL_FILE: &str = "SKILL.md";
const NAME_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 1024;

/// Metadata of one skill, read from the frontmatter of its `SKILL.md`.
#[derive(Debug)]
pub struct SkillsMeta {
    /// Absolute path of `SKILL.md`.
    pub path: String,
    /// At most 64 characters.
    pub name: String,
    /// At most 1024 characters.
    pub description: String,
}

pub(crate) fn scan(root: &Path, inputs: &mut scan::Inputs) -> Result<Vec<SkillsMeta>> {
    let mut skills = Vec::new();
    walk(root, &mut skills, inputs)?;
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    for pair in skills.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(scan::error(
                Path::new(&pair[1].path),
                format!("duplicate skill {} in {}", pair[1].name, pair[0].path),
            ));
        }
    }
    Ok(skills)
}

fn walk(dir: &Path, skills: &mut Vec<SkillsMeta>, inputs: &mut scan::Inputs) -> Result<()> {
    if !inputs.directory(dir)? {
        return Ok(());
    }
    let file = dir.join(SKILL_FILE);
    if let Some(text) = inputs.read(&file)? {
        let meta = parse(&file, &text)?;
        for text in [&meta.path, &meta.name, &meta.description] {
            scan::xml(&file, text)?;
        }
        skills.push(meta);
        return Ok(());
    }
    for path in scan::entries(dir)? {
        if fs::symlink_metadata(&path)
            .map_err(|e| scan::error(&path, e))?
            .is_dir()
        {
            walk(&path, skills, inputs)?;
        }
    }
    Ok(())
}

fn parse(path: &Path, content: &str) -> Result<SkillsMeta> {
    let frontmatter = extract_frontmatter(content)
        .ok_or_else(|| scan::error(path, "frontmatter block not found or malformed"))?;
    let docs = YamlLoader::load_from_str(&frontmatter)
        .map_err(|e| scan::error(path, format!("invalid YAML frontmatter: {e}")))?;
    let fields = docs
        .first()
        .and_then(Yaml::as_hash)
        .ok_or_else(|| scan::error(path, "expected a YAML mapping in the frontmatter"))?;
    let required = |key: &str, limit: usize| {
        fields
            .get(&Yaml::String(key.to_owned()))
            .and_then(Yaml::as_str)
            .filter(|text| !text.is_empty())
            .map(|text| text.chars().take(limit).collect::<String>())
            .ok_or_else(|| scan::error(path, format!("missing required field `{key}`")))
    };
    Ok(SkillsMeta {
        path: fs::canonicalize(path)
            .map_err(|e| scan::error(path, e))?
            .into_os_string()
            .into_string()
            .map_err(|_| scan::error(path, "invalid UTF-8 path"))?,
        name: required("name", NAME_MAX)?,
        description: required("description", DESCRIPTION_MAX)?,
    })
}

fn extract_frontmatter(content: &str) -> Option<String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return None;
    }

    let mut frontmatter = String::new();
    for line in lines {
        if line.trim_end() == "---" {
            return Some(frontmatter);
        }
        frontmatter.push_str(line);
        frontmatter.push('\n');
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{DESCRIPTION_MAX, NAME_MAX, scan};

    fn skill_dir(tmp: &TempDir, name: &str, body: &str) -> std::path::PathBuf {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).expect("create the skill dir");
        fs::write(dir.join("SKILL.md"), body).expect("write the skill file");
        dir
    }

    fn frontmatter(fields: &str) -> String {
        format!("---\n{fields}---\n\nbody\n")
    }

    #[test]
    fn a_skill_exposes_its_name_description_and_path() {
        let tmp = TempDir::new().expect("create a temp dir");
        let dir = skill_dir(
            &tmp,
            "alpha",
            &frontmatter("name: alpha\ndescription: does things\n"),
        );
        let meta = scan(&dir, &mut Default::default())
            .expect("read the skill")
            .pop()
            .expect("one skill");
        assert_eq!(meta.name, "alpha");
        assert_eq!(meta.description, "does things");
        assert_eq!(
            meta.path,
            fs::canonicalize(dir.join("SKILL.md"))
                .expect("canonicalize the skill file")
                .to_string_lossy()
        );
    }

    #[test]
    fn a_missing_name_or_description_is_an_error() {
        let tmp = TempDir::new().expect("create a temp dir");
        let no_name = skill_dir(&tmp, "one", &frontmatter("description: d\n"));
        assert!(scan(&no_name, &mut Default::default()).is_err());

        let no_description = skill_dir(&tmp, "two", &frontmatter("name: two\n"));
        assert!(scan(&no_description, &mut Default::default()).is_err());
    }

    #[test]
    fn a_document_without_frontmatter_is_an_error() {
        let tmp = TempDir::new().expect("create a temp dir");
        let dir = skill_dir(&tmp, "plain", "no frontmatter here\n");
        assert!(scan(&dir, &mut Default::default()).is_err());
    }

    #[test]
    fn long_fields_are_truncated() {
        let tmp = TempDir::new().expect("create a temp dir");
        let name = "n".repeat(NAME_MAX + 10);
        let description = "d".repeat(DESCRIPTION_MAX + 10);
        let dir = skill_dir(
            &tmp,
            "long",
            &frontmatter(&format!("name: {name}\ndescription: {description}\n")),
        );
        let meta = scan(&dir, &mut Default::default())
            .expect("read the skill")
            .pop()
            .expect("one skill");
        assert_eq!(meta.name.chars().count(), NAME_MAX);
        assert_eq!(meta.description.chars().count(), DESCRIPTION_MAX);
    }

    #[test]
    fn the_scan_stops_at_the_first_skill_file() {
        let tmp = TempDir::new().expect("create a temp dir");
        skill_dir(&tmp, "alpha", &frontmatter("name: alpha\ndescription: d\n"));
        let nested = tmp.path().join("group");
        let inner = nested.join("beta");
        fs::create_dir_all(&inner).expect("create the nested skill dir");
        fs::write(
            inner.join("SKILL.md"),
            frontmatter("name: beta\ndescription: d\n"),
        )
        .expect("write the nested skill file");

        let names: Vec<String> = scan(tmp.path(), &mut Default::default())
            .expect("scan skills")
            .into_iter()
            .map(|meta| meta.name)
            .collect();
        assert_eq!(names, ["alpha", "beta"]);

        fs::write(inner.join("SKILL.md"), frontmatter("name: beta\n"))
            .expect("drop the description");
        assert!(scan(tmp.path(), &mut Default::default()).is_err());
    }

    #[test]
    fn a_missing_root_scans_to_nothing() {
        let missing = Path::new("no-such-skill-root");
        assert!(
            scan(missing, &mut Default::default())
                .expect("missing directory")
                .is_empty()
        );
    }
}
