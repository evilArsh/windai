use crate::tools::Skill;
use wind_ai::{Content, Message, Role};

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
    let mut section = String::new();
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
