use agent::context::ModelId;
use guide::GuideRegistry;
use module::{MOD_MANIFEST, Manifest, ModFiles, ModPackage, ModPreview};
use module_models::{ModelKey, ModelRule, ProviderFile, RulePreview, provider_path};
use serde_json::Value;
use topic::{Modules, Result, TopicHandle};

pub fn new_mod(name: String, enabled: bool) -> ModFiles {
    let manifest = Manifest {
        name: name.clone(),
        version: "1".into(),
        default_enabled: enabled,
        description: None,
    };
    ModFiles {
        name,
        revision: None,
        files: [(
            MOD_MANIFEST.to_owned(),
            serde_json::to_string_pretty(&manifest).expect("manifest serialization failed"),
        )]
        .into(),
    }
}

pub const QUICKSTART: &str = "quickstart";

#[derive(PartialEq)]
pub struct Login {
    provider_json: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").finish_non_exhaustive()
    }
}

impl Login {
    pub fn new(provider: &ProviderFile) -> Self {
        Self {
            provider_json: serde_json::to_string_pretty(provider)
                .expect("provider serialization failed"),
        }
    }

    pub fn files(self, current: Option<ModFiles>) -> ModFiles {
        let mut path = provider_path(1);
        let mut files = match current {
            None => new_mod(QUICKSTART.to_owned(), true),
            Some(mut current) => {
                let mut index = 2;
                while current.files.keys().any(|p| p.eq_ignore_ascii_case(&path)) {
                    path = provider_path(index);
                    index += 1;
                }
                current.files.clear();
                current
            }
        };
        files.files.insert(path, self.provider_json);
        files
    }
}

#[derive(Debug, PartialEq)]
pub enum EditRequest {
    Help(&'static str),
    PreviewLogin(Login),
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
    Preview(ModPreview, ModFiles),
    LoginPreview(ModFiles),
    PreviewRule(RulePreview, ModelRule),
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
            Self::PreviewLogin(login) => {
                let current = if modules.list_mods()?.iter().any(|m| m.name() == QUICKSTART) {
                    Some(modules.read_mod(QUICKSTART.to_owned()).await?)
                } else {
                    None
                };
                let files = login.files(current);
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
            Self::Preview(files) => {
                EditReply::Preview(modules.preview_mod(files.clone()).await?, files)
            }
            Self::PreviewRule(change, body) => {
                EditReply::PreviewRule(modules.preview_rule(change.clone(), body).await?, change)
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
