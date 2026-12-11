use crate::tools::{NAME_MAX, SEPARATOR, ToolId, escape};
use nanoid::{alphabet::HEX_LOWERCASE, nanoid};
use std::collections::{HashMap, HashSet};

const SHORT_LEN: usize = 10;
const FULL_LEN: usize = 21;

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
        let alias = self.aliases.entry(id.prefix()).or_insert_with(|| {
            Self::allocate(&mut self.short_ids, nanoid!(SHORT_LEN, &HEX_LOWERCASE))
        });
        let name = format!("{alias}{SEPARATOR}{}", escape(&id.tool_name));
        if name.len() > NAME_MAX {
            log::warn!("tool name {name} exceeds {NAME_MAX} bytes, declaration skipped");
            return None;
        }
        Some(name)
    }

    fn allocate(short_ids: &mut HashSet<String>, candidate: String) -> String {
        if short_ids.insert(candidate.clone()) {
            candidate
        } else {
            nanoid!(FULL_LEN, &HEX_LOWERCASE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FULL_LEN, SHORT_LEN, ToolId, ToolNames};
    use crate::tools::{NAME_MAX, SEPARATOR};
    use std::collections::HashSet;

    #[test]
    fn a_short_id_collision_uses_a_full_length_nanoid() {
        let candidate = "a".repeat(SHORT_LEN);
        let mut used = HashSet::new();
        assert_eq!(ToolNames::allocate(&mut used, candidate.clone()), candidate);
        let fallback = ToolNames::allocate(&mut used, candidate);
        assert_eq!(fallback.len(), FULL_LEN);
        assert_eq!(used.len(), 1);
    }

    #[test]
    fn only_long_names_use_the_shared_service_alias() {
        let mut names = ToolNames::default();
        let mut id = ToolId::new("mcp", &"s".repeat(43), "fetch", "read");
        assert_eq!(id.full_name().len(), NAME_MAX);
        assert_eq!(names.encode(&id), Some(id.full_name()));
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
