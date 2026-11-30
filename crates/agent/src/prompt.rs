use crate::tools::Skill;
use wind_ai::{Content, Message, Role};

/// 技能目录前的行为说明
const SKILL_HINT: &str = "The skills below provide specialized instructions. When a task matches \
a skill's description, read its SKILL.md with the file read tool before starting the task. \
Relative paths in a skill resolve against the directory of its SKILL.md.";

pub(crate) fn system_message(prompts: Vec<String>, skills: Vec<Skill>) -> Option<Message> {
    let mut sections: Vec<String> = prompts
        .into_iter()
        .map(|prompt| prompt.trim().to_owned())
        .filter(|prompt| !prompt.is_empty())
        .collect();

    if !skills.is_empty() {
        sections.push(skills_section(&skills));
    }

    let text = sections.join("\n\n");
    (!text.is_empty()).then(|| Message::new(Role::System, vec![Content::new_text(text)]))
}

fn skills_section(skills: &[Skill]) -> String {
    let mut section = String::from(SKILL_HINT);
    section.push_str("\n\n<available_skills>");
    for skill in skills {
        section.push_str("\n<skill>\nname: ");
        section.push_str(&skill.name);
        section.push_str("\ndescription: ");
        section.push_str(&skill.description);
        section.push_str("\nlocation: ");
        section.push_str(&skill.path);
        section.push_str("\n</skill>");
    }
    section.push_str("\n</available_skills>");
    section
}

#[cfg(test)]
mod tests {
    use super::system_message;
    use crate::tools::Skill;
    use wind_ai::Role;

    fn skill(name: &str, description: &str, path: &str) -> Skill {
        Skill {
            name: name.into(),
            description: description.into(),
            path: path.into(),
            source: None,
            license: None,
            compatibility: None,
            metadata: None,
            allowed_tools: None,
        }
    }

    #[test]
    fn prompts_come_before_the_skill_catalog_in_one_system_message() {
        let message = system_message(
            vec!["first prompt".into(), "  second prompt\n".into()],
            vec![skill("alpha", "does things", "/skills/alpha/SKILL.md")],
        )
        .expect("build the system message");
        assert_eq!(message.role, Role::System);
        let text = message.to_text();
        assert!(text.starts_with("first prompt\n\nsecond prompt\n\n"));
        let catalog = text.find("<available_skills>").expect("hold the catalog");
        assert_eq!(
            &text[catalog..],
            concat!(
                "<available_skills>\n",
                "<skill>\n",
                "name: alpha\n",
                "description: does things\n",
                "location: /skills/alpha/SKILL.md\n",
                "</skill>\n",
                "</available_skills>"
            )
        );
    }

    #[test]
    fn skills_alone_still_produce_a_message() {
        let text = system_message(
            Vec::new(),
            vec![skill("alpha", "does things", "/a/SKILL.md")],
        )
        .expect("build the system message")
        .to_text();
        assert!(text.contains("name: alpha"));
        assert!(text.contains("location: /a/SKILL.md"));
    }

    #[test]
    fn blank_prompts_and_missing_skills_produce_nothing() {
        assert!(system_message(Vec::new(), Vec::new()).is_none());
        assert!(system_message(vec!["\n\t ".into()], Vec::new()).is_none());
    }
}
