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
    Saved(String),
}

impl EditRequest {
    pub async fn run(self, modules: Modules, topic: &TopicHandle) -> Result<EditReply> {
        Ok(match self {
            Self::ModSpec => EditReply::Spec(modules.mod_spec()?),
            Self::RuleSpec => EditReply::Spec(modules.rule_spec()?),
            Self::Initialize(files) => {
                let name = modules.install(files).await?.name;
                match topic.enable_mod(&name).await {
                    Ok(()) => EditReply::Saved(format!("已安装并启用 {name}")),
                    Err(error) => EditReply::Saved(format!("已安装 {name}，启用失败 · 请通过 /mods 重试 · {error}")),
                }
            }
            Self::Read(args) => EditReply::Files(modules.read_mod(args).await?),
            Self::Rule(args) => EditReply::Rule(modules.read_rule(args).await?),
            Self::Preview(files) => EditReply::Preview(modules.preview_mod(files).await?),
            Self::PreviewRule(args) => EditReply::PreviewRule(modules.preview_rule(args).await?),
            Self::Save(files) => {
                if files.revision.is_none() {
                    let installed = modules.install(files).await?;
                    EditReply::Saved(format!("已安装 {} · 在 Mod 列表中启用", installed.name))
                } else {
                    let updated = modules.update(files).await?;
                    EditReply::Saved(format!("已更新 {}", updated.name))
                }
            }
            Self::SaveRule(change) => {
                let message = format!(
                    "已{} {}/{} 的规则",
                    if change.rule.is_none() {
                        "清除"
                    } else {
                        "保存"
                    },
                    change.source,
                    change.model
                );
                modules.write_rule(change).await?;
                EditReply::Saved(message)
            }
        })
    }
}
