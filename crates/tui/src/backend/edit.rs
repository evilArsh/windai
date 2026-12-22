use agent::context::ModelId;
use guide::GuideRegistry;
use module::{ModFiles, ModPackage, ModPreview};
use module_models::{ModelKey, ModelRule, RulePreview};
use serde_json::Value;
use topic::{Modules, Result, TopicHandle};

#[derive(Debug, PartialEq)]
pub enum EditRequest {
    Help(&'static str),
    PreviewLogin(ModFiles),
    SaveLogin(ModFiles),
    Read(String),
    Rule(ModelId),
    Preview(ModFiles),
    PreviewRule(ModelRule, Value),
    Save(ModFiles),
    SaveRule(ModelRule),
}

pub enum EditReply {
    Help(guide::GuidePage),
    Files(ModFiles),
    Rule(ModelRule),
    Preview(ModPreview),
    LoginPreview(ModFiles),
    PreviewRule(RulePreview),
    Saved,
    EnableFailed(String),
}

impl EditRequest {
    pub async fn run(
        self,
        modules: Modules,
        topic: &TopicHandle,
        guides: &GuideRegistry,
    ) -> Result<EditReply> {
        Ok(match self {
            Self::Help(id) => EditReply::Help(guides.read(id)?.clone()),
            Self::PreviewLogin(mut files) => {
                if modules.list_mods()?.iter().any(|m| m.name() == files.name) {
                    let current = modules.read_mod(files.name.clone()).await?;
                    files.revision = current.revision;
                    files.files.remove(module::MOD_MANIFEST);
                    if let Some((mut path, provider)) = files.files.pop_first() {
                        let mut index = 2;
                        while current.files.keys().any(|p| p.eq_ignore_ascii_case(&path)) {
                            path = module_models::provider_path(index);
                            index += 1;
                        }
                        files.files.insert(path, provider);
                    }
                }
                modules.preview_mod(files.clone()).await?;
                EditReply::LoginPreview(files)
            }
            Self::Read(id) => EditReply::Files(modules.read_mod(id).await?),
            Self::Rule(id) => EditReply::Rule(
                modules
                    .read_rule(ModelKey {
                        source: id.source,
                        model: id.name,
                    })
                    .await?,
            ),
            Self::Preview(files) => EditReply::Preview(modules.preview_mod(files).await?),
            Self::PreviewRule(change, body) => {
                EditReply::PreviewRule(modules.preview_rule(change, body).await?)
            }
            Self::SaveLogin(files) => {
                let package = save(&modules, files).await?;
                match topic.set_mod_enabled(package.name(), true).await {
                    Ok(()) => EditReply::Saved,
                    Err(error) => EditReply::EnableFailed(error.to_string()),
                }
            }
            Self::Save(files) => {
                save(&modules, files).await?;
                EditReply::Saved
            }
            Self::SaveRule(change) => {
                modules.write_rule(change).await?;
                EditReply::Saved
            }
        })
    }
}

async fn save(modules: &Modules, files: ModFiles) -> Result<ModPackage> {
    if files.revision.is_some() {
        modules.update(files).await
    } else {
        modules.install(files).await
    }
}
