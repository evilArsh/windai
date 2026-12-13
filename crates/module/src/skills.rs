use super::{FileStamp, Result, scan};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use yaml_rust2::Yaml;
use yaml_rust2::YamlLoader;
use yaml_rust2::yaml::Hash;

/// 技能的入口文件
const SKILL_FILE: &str = "SKILL.md";
/// 技能名的字符上限
const NAME_MAX: usize = 64;
/// 技能描述的字符上限
const DESCRIPTION_MAX: usize = 1024;
/// 兼容性说明的字符上限
const COMPATIBILITY_MAX: usize = 500;

/// Metadata of one skill, read from the frontmatter of its `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct SkillsMeta {
    /// Absolute path of `SKILL.md`.
    pub path: String,
    /// At most 64 characters.
    pub name: String,
    /// At most 1024 characters.
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// At most 500 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<HashMap<String, String>>,
    #[serde(rename = "allowed-tools", skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<String>,
    #[serde(skip_serializing)]
    #[schemars(skip)]
    pub stamp: FileStamp,
}

#[derive(Debug, thiserror::Error)]
enum SkillsError {
    #[error("SKILL.md not found")]
    SkillFileNotFound,
    #[error("frontmatter block not found or malformed")]
    FrontmatterNotFound,
    #[error("missing required field `{0}`")]
    MissingField(String),
    #[error("invalid YAML frontmatter: {0}")]
    Yaml(String),
    #[error("io error: {0}")]
    Io(String),
}

/// 递归扫描技能，遇到含 `SKILL.md` 的目录即取该目录并停止下探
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
    if inputs.track(dir)?.is_none() {
        return Ok(());
    }
    let file = dir.join(SKILL_FILE);
    if inputs.track(&file)?.is_some() {
        let meta = from_dir(dir).map_err(|e| scan::error(&file, e))?;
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

fn from_dir(dir: &Path) -> std::result::Result<SkillsMeta, SkillsError> {
    let skill_file = dir.join(SKILL_FILE);
    if !skill_file.is_file() {
        return Err(SkillsError::SkillFileNotFound);
    }
    let metadata = fs::metadata(&skill_file).map_err(|error| SkillsError::Io(error.to_string()))?;
    let bytes = fs::read(&skill_file).map_err(|error| SkillsError::Io(error.to_string()))?;
    let stamp = FileStamp::of_bytes(&bytes, &metadata);
    let content = String::from_utf8(bytes).map_err(|error| SkillsError::Io(error.to_string()))?;
    let frontmatter = extract_frontmatter(&content)?;
    let mut meta = parse_frontmatter(&frontmatter)?;
    meta.stamp = stamp;
    meta.path = fs::canonicalize(&skill_file)
        .map_err(|error| SkillsError::Io(error.to_string()))?
        .into_os_string()
        .into_string()
        .map_err(|_| SkillsError::Io("invalid UTF-8 path".into()))?;
    Ok(meta)
}

fn parse_frontmatter(frontmatter: &str) -> std::result::Result<SkillsMeta, SkillsError> {
    let docs = YamlLoader::load_from_str(frontmatter)
        .map_err(|error| SkillsError::Yaml(error.to_string()))?;
    let doc = docs
        .first()
        .ok_or_else(|| SkillsError::Yaml("empty YAML document".to_string()))?;
    let hash = doc
        .as_hash()
        .ok_or_else(|| SkillsError::Yaml("frontmatter is not a mapping".to_string()))?;

    let name = get_str(hash, "name").unwrap_or_default();
    let description = get_str(hash, "description").unwrap_or_default();
    if name.is_empty() {
        return Err(SkillsError::MissingField("name".to_string()));
    }
    if description.is_empty() {
        return Err(SkillsError::MissingField("description".to_string()));
    }

    Ok(SkillsMeta {
        path: String::new(),
        stamp: FileStamp::default(),
        name: truncate(name, NAME_MAX),
        description: truncate(description, DESCRIPTION_MAX),
        license: get_str(hash, "license").map(str::to_string),
        compatibility: get_str(hash, "compatibility")
            .map(|value| truncate(value, COMPATIBILITY_MAX)),
        metadata: get_metadata(hash),
        allowed_tools: get_str(hash, "allowed-tools").map(str::to_string),
    })
}

fn get_str<'a>(hash: &'a Hash, key: &str) -> Option<&'a str> {
    hash.get(&Yaml::String(key.to_string()))
        .and_then(Yaml::as_str)
}

fn get_metadata(hash: &Hash) -> Option<HashMap<String, String>> {
    let metadata = hash.get(&Yaml::String("metadata".to_string()))?.as_hash()?;
    let map = metadata
        .iter()
        .filter_map(|(key, value)| Some((key.as_str()?.to_string(), value.as_str()?.to_string())))
        .collect();
    Some(map)
}

fn extract_frontmatter(content: &str) -> std::result::Result<String, SkillsError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(SkillsError::FrontmatterNotFound);
    }

    let mut frontmatter = String::new();
    for line in lines {
        if line.trim_end() == "---" {
            return Ok(frontmatter);
        }
        frontmatter.push_str(line);
        frontmatter.push('\n');
    }
    Err(SkillsError::FrontmatterNotFound)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        text.chars().take(max).collect()
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{DESCRIPTION_MAX, NAME_MAX, from_dir, scan};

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
    fn every_frontmatter_field_is_kept() {
        let tmp = TempDir::new().expect("create a temp dir");
        let dir = skill_dir(
            &tmp,
            "alpha",
            &frontmatter(
                "name: alpha\ndescription: does things\nlicense: MIT\ncompatibility: needs git\n\
                 metadata:\n  owner: wind\nallowed-tools: read write\n",
            ),
        );
        let meta = from_dir(&dir).expect("read the skill");
        assert_eq!(meta.name, "alpha");
        assert_eq!(meta.description, "does things");
        assert_eq!(meta.license.as_deref(), Some("MIT"));
        assert_eq!(meta.compatibility.as_deref(), Some("needs git"));
        assert_eq!(meta.allowed_tools.as_deref(), Some("read write"));
        assert_eq!(
            meta.metadata
                .as_ref()
                .and_then(|metadata| metadata.get("owner"))
                .map(String::as_str),
            Some("wind")
        );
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
        assert!(from_dir(&no_name).is_err());

        let no_description = skill_dir(&tmp, "two", &frontmatter("name: two\n"));
        assert!(from_dir(&no_description).is_err());
    }

    #[test]
    fn a_document_without_frontmatter_is_an_error() {
        let tmp = TempDir::new().expect("create a temp dir");
        let dir = skill_dir(&tmp, "plain", "no frontmatter here\n");
        assert!(from_dir(&dir).is_err());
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
        let meta = from_dir(&dir).expect("read the skill");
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
