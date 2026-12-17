use module::{ModFiles, ModPreview, ModelRule, RulePreview};
use topic::{ModName, ModelKey, Modules, Result, RuleExample, TopicHandle};

#[derive(Debug, PartialEq)]
pub enum EditRequest {
    ModSpec,
    RuleSpec,
    Initialize(ModFiles),
    Read(ModName),
    Rule(ModelKey),
    Preview(ModFiles),
    PreviewRule(RuleExample),
    Save(ModFiles),
    SaveRule(ModelRule),
}

pub enum EditReply {
    Spec(serde_json::Value),
    Files(ModFiles),
    Rule(ModelRule),
    Preview(ModPreview),
    PreviewRule(RulePreview),
    Saved,
    EnableFailed(String),
}

impl EditRequest {
    pub async fn run(self, modules: Modules, topic: &TopicHandle) -> Result<EditReply> {
        Ok(match self {
            Self::ModSpec => EditReply::Spec(modules.mod_spec()?),
            Self::RuleSpec => EditReply::Spec(modules.rule_spec()?),
            Self::Initialize(files) => {
                let name = modules.install(files).await?.name;
                match topic.enable_mod(&name).await {
                    Ok(()) => EditReply::Saved,
                    Err(error) => EditReply::EnableFailed(error.to_string()),
                }
            }
            Self::Read(args) => EditReply::Files(modules.read_mod(args).await?),
            Self::Rule(args) => EditReply::Rule(modules.read_rule(args).await?),
            Self::Preview(files) => EditReply::Preview(modules.preview_mod(files).await?),
            Self::PreviewRule(args) => EditReply::PreviewRule(modules.preview_rule(args).await?),
            Self::Save(files) => {
                if files.revision.is_none() {
                    modules.install(files).await?;
                } else {
                    modules.update(files).await?;
                }
                EditReply::Saved
            }
            Self::SaveRule(change) => {
                modules.write_rule(change).await?;
                EditReply::Saved
            }
        })
    }
}
