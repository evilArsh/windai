use crate::tools::{NAME_MAX, SEPARATOR, ToolId, escape};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const SHORT_LEN: usize = 16;

#[derive(Default)]
pub(super) struct ToolNames {
    aliases: HashMap<String, String>,
    short_ids: HashSet<String>,
}

impl ToolNames {
    pub fn encode(&mut self, id: &ToolId) -> Option<String> {
        let full = id.declared_name()?;
        if full.len() <= NAME_MAX {
            return Some(full);
        }
        let alias = self.alias(id.prefix()).to_owned();
        let suffix = escape(&id.tool_name);
        if alias.len() + SEPARATOR.len() + suffix.len() <= NAME_MAX {
            return Some(format!("{alias}{SEPARATOR}{suffix}"));
        }
        let hash = self.alias(full);
        let max = NAME_MAX - alias.len() - SEPARATOR.len() * 2 - hash.len();
        Some(format!(
            "{alias}{SEPARATOR}{hash}{SEPARATOR}{}",
            &suffix[..max]
        ))
    }

    fn alias(&mut self, key: String) -> &str {
        self.aliases
            .entry(key)
            .or_insert_with_key(|key| Self::allocate(&mut self.short_ids, key))
    }

    fn allocate(short_ids: &mut HashSet<String>, prefix: &str) -> String {
        let mut attempt = 0u64;
        loop {
            let digest = Sha256::new()
                .chain_update(prefix)
                .chain_update(attempt.to_be_bytes())
                .finalize();
            let candidate = format!("{digest:x}")[..SHORT_LEN].to_owned();
            if short_ids.insert(candidate.clone()) {
                return candidate;
            }
            attempt += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SHORT_LEN, ToolId, ToolNames};
    use crate::tools::{NAME_MAX, SEPARATOR};
    use std::collections::HashSet;

    #[test]
    fn collisions_are_resolved_deterministically_and_very_long_suffixes_are_distinct() {
        let mut used = HashSet::new();
        let first = ToolNames::allocate(&mut used, "prefix");
        let second = ToolNames::allocate(&mut used, "prefix");
        assert_ne!(first, second);
        assert_eq!(
            second,
            ToolNames::allocate(&mut HashSet::from([first]), "prefix")
        );
        let mut id = ToolId::new("mcp", "user", "source", &"x".repeat(100));
        let mut names = ToolNames::default();
        let original = names.encode(&id).unwrap();
        assert_eq!(original.len(), NAME_MAX);
        assert_eq!(original, ToolNames::default().encode(&id).unwrap());
        id.tool_name.push('x');
        assert_ne!(original, names.encode(&id).unwrap());
    }

    #[test]
    fn only_long_names_use_the_shared_service_alias() {
        let mut names = ToolNames::default();
        let mut id = ToolId::new("mcp", &"s".repeat(43), "fetch", "read");
        let full = id.declared_name().unwrap();
        assert_eq!(full.len(), NAME_MAX);
        assert_eq!(names.encode(&id), Some(full));
        id.tool_name = "reads".into();
        let short = names.encode(&id).unwrap();
        let (alias, tool) = short.split_once(SEPARATOR).unwrap();
        assert_eq!(alias.len(), SHORT_LEN);
        assert_eq!(tool, id.tool_name);
        id.tool_name = "write".into();
        assert_eq!(
            names.encode(&id).unwrap(),
            format!("{alias}{SEPARATOR}write")
        );
    }

    #[test]
    fn a_dotted_name_is_escaped_and_restored() {
        let mut names = ToolNames::default();
        let id = ToolId::new("agent", "test", "model", "gpt-6.2-sol");
        let declared = names.encode(&id).expect("escape the dotted name");
        assert_eq!(declared, "agent_m_test_m_model_m_gpt-6_d_2-sol");
        assert_eq!(ToolId::from_full_name(&declared), Some(id));
    }

    #[test]
    fn ambiguous_segments_and_boundaries_are_skipped() {
        let mut names = ToolNames::default();
        for id in [
            ToolId::new("m_m_cp", "mod", "server", "tool"),
            ToolId::new("mcp", "a_m_b", "server", "tool"),
            ToolId::new("mcp", "mod", "a_m_b", "tool"),
            ToolId::new("mcp", "mod", "server", "a_m_b"),
            ToolId::new("mcp", "mod_m", "server", "tool"),
        ] {
            assert!(names.encode(&id).is_none(), "{id:?}");
        }
    }
}
