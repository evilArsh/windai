use guide::GuideView;
use module::{ModFiles, ModInfo, ModPreview};
use module_models::{ModelRule, RulePreview};
use topic::{ModName, ModelKey, Modules, Result, RuleExample, TopicHandle};

#[derive(Debug, PartialEq)]
pub enum EditRequest {
    Help(&'static str),
    PreviewLogin(ModFiles),
    SaveLogin(ModFiles),
    Read(ModName),
    Rule(ModelKey),
    Preview(ModFiles),
    PreviewRule(RuleExample),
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
        guides: &GuideView,
    ) -> Result<EditReply> {
        Ok(match self {
            Self::Help(id) => EditReply::Help(guides.read(id)?.clone()),
            Self::PreviewLogin(mut files) => {
                if modules
                    .list_mods()?
                    .iter()
                    .any(|m| m.manifest.name == files.id.to_string())
                {
                    let current = modules
                        .read_mod(ModName {
                            name: files.id.to_string(),
                        })
                        .await?;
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
            Self::Read(args) => EditReply::Files(modules.read_mod(args).await?),
            Self::Rule(args) => EditReply::Rule(modules.read_rule(args).await?),
            Self::Preview(files) => EditReply::Preview(modules.preview_mod(files).await?),
            Self::PreviewRule(args) => EditReply::PreviewRule(modules.preview_rule(args).await?),
            Self::SaveLogin(files) => {
                let info = save(&modules, files).await?;
                match topic.enable_mod(info.id.to_string()).await {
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

async fn save(modules: &Modules, files: ModFiles) -> Result<ModInfo> {
    if files.revision.is_some() {
        modules.update(files).await
    } else {
        modules.install(files).await
    }
}
