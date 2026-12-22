use crate::{GuidePage, GuideRegistry, GuideView, TopicTools};
use agent::error::Result;
use agent::tools::ToolId;
use module::{ModFiles, ModPackage, ResourceDiagnostic};
use module_models::{ModelKey, ModelRule, RulePreview};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use tools::{ToolHost, ToolRouter, tool, tool_handler, tool_router};
use topic::Modules;

/// A proposed rewrite rule and a sample request
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RuleExample {
    /// Model rule to apply to the sample
    change: ModelRule,
    /// Sample JSON request body before rewriting
    body: Value,
}

pub struct GuideTools {
    view: GuideView,
    modules: Modules,
    routes: Arc<ToolRouter<Self>>,
}

impl GuideTools {
    pub(crate) fn register(registry: &mut GuideRegistry) -> Result<()> {
        let mut routes = Self::management();
        if registry
            .resources()
            .get(module_models::RESOURCE_TYPE)
            .is_some()
        {
            routes.merge(Self::rules())?;
        }
        let routes = Arc::new(routes);
        registry.register_source(Self::SOURCE, move |registry, context| {
            Arc::new(Self {
                view: registry.view(&context.runtime.resources),
                modules: context.modules.clone(),
                routes: routes.clone(),
            })
        })
    }
}

#[tool_handler(source = "guide", router = self.routes)]
impl ToolHost for GuideTools {
    fn instructions(&self) -> Option<&str> {
        Some(
            "Before editing shared resources, use guide/list to find instructions and guide/read to retrieve a page. Preview changes before writing.",
        )
    }
}

#[tool_router(router = management, server = Self::SOURCE)]
impl GuideTools {
    #[tool(
        description = "List available instructions, file formats and examples. Read the relevant page before editing."
    )]
    pub fn list(&self) -> BTreeMap<&str, &str> {
        self.view.index()
    }

    #[tool(description = "Read a guide page, including its workflow and schemas.")]
    pub fn read(
        &self,
        /// Page ID from guide/list
        id: String,
    ) -> Result<&GuidePage> {
        self.view.read(&id)
    }

    #[tool(description = "List installed Mods, including disabled ones.")]
    pub fn list_mods(&self) -> topic::Result<Vec<ModPackage>> {
        self.modules.list_mods()
    }

    #[tool(description = "Show Mod scan errors and whether the last valid version remains active.")]
    pub fn diagnostics(&self) -> topic::Result<Vec<ResourceDiagnostic>> {
        self.modules.diagnostics()
    }

    #[tool(description = "Read a Mod's editable files and revision.")]
    async fn read_mod(
        &self,
        /// Installed Mod name from guide/list_mods
        name: String,
    ) -> topic::Result<ModFiles> {
        self.modules.read_mod(name).await
    }

    #[tool(
        description = "Validate a Mod installation or update and preview affected files and models."
    )]
    pub async fn preview_mod(&self, args: ModFiles) -> topic::Result<module::ModPreview> {
        self.modules.preview_mod(args).await
    }

    #[tool(description = "Install a new Mod without enabling it in this topic.")]
    pub async fn install(&self, args: ModFiles) -> topic::Result<ModPackage> {
        self.modules.install(args).await
    }

    #[tool(description = "Update shared Mod files for all topics using the Mod.")]
    pub async fn update(&self, args: ModFiles) -> topic::Result<ModPackage> {
        self.modules.update(args).await
    }

    #[tool(description = "Rescan installed Mods and retry failed MCP services.")]
    pub async fn rescan(&self) -> topic::Result<Vec<ModPackage>> {
        self.modules.rescan().await
    }
}

#[tool_router(router = rules, server = Self::SOURCE)]
impl GuideTools {
    #[tool(description = "Read a model's request rewrite rule and Mod revision.")]
    pub async fn read_rule(&self, target: ModelKey) -> topic::Result<ModelRule> {
        self.modules.read_rule(target).await
    }

    #[tool(description = "Check a model's request rewrite rule without saving it.")]
    pub async fn validate_rule(&self, args: ModelRule) -> topic::Result<()> {
        self.modules.validate_rule(args).await
    }

    #[tool(description = "Preview a request rewrite without contacting the provider.")]
    async fn preview_rule(&self, args: RuleExample) -> topic::Result<RulePreview> {
        self.modules.preview_rule(args.change, args.body).await
    }

    #[tool(description = "Set or remove a model's request rewrite rule across all topics.")]
    pub async fn write_rule(&self, args: ModelRule) -> topic::Result<ModPackage> {
        self.modules.write_rule(args).await
    }
}

pub fn approval_scope(id: &ToolId) -> Option<&'static str> {
    if id.source != tools::BUILTIN_SOURCE || id.host_source != id.server_name {
        return None;
    }
    match (id.host_source.as_str(), id.tool_name.as_str()) {
        (GuideTools::SOURCE, GuideTools::WRITE_RULE_TOOL_NAME) => {
            Some("All topics using this model")
        }
        (GuideTools::SOURCE, GuideTools::UPDATE_TOOL_NAME) => Some("All topics using this Mod"),
        (GuideTools::SOURCE, GuideTools::INSTALL_TOOL_NAME) => Some("Shared Mod directory"),
        (TopicTools::SOURCE, _) => Some("This topic"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{GuideTools, approval_scope};
    use agent::tools::ToolId;
    use serde_json::json;
    use tools::{BUILTIN_SOURCE, ToolRequest};

    #[test]
    fn only_the_registered_host_can_supply_a_builtin_approval_scope() {
        let mut id = ToolId::new(
            GuideTools::SOURCE,
            BUILTIN_SOURCE,
            GuideTools::SOURCE,
            GuideTools::WRITE_RULE_TOOL_NAME,
        );
        assert_eq!(approval_scope(&id), Some("All topics using this model"));
        id.host_source = "mcp".into();
        assert!(approval_scope(&id).is_none());
    }

    #[test]
    fn rule_tools_reject_fields_outside_their_own_inputs() {
        let routes = GuideTools::rules();
        let target = json!({"source":"demo","model":"chat"});
        let change = json!({"source":"demo","model":"chat","revision":"r","rule":null});
        for (tool, arguments) in [
            (GuideTools::READ_RULE_TOOL_NAME, target),
            (GuideTools::WRITE_RULE_TOOL_NAME, change.clone()),
            (
                GuideTools::PREVIEW_RULE_TOOL_NAME,
                json!({"change": change, "body": {}}),
            ),
        ] {
            let mut request = ToolRequest {
                source: BUILTIN_SOURCE.into(),
                server_name: GuideTools::SOURCE.into(),
                tool_name: tool.into(),
                arguments,
            };
            routes.validate(&request).unwrap();
            request.arguments["extra"] = json!(true);
            assert!(
                routes.validate(&request).is_err(),
                "{tool} accepted an unknown field"
            );
        }
    }

    #[test]
    fn rule_schema_distinguishes_omission_from_removal() {
        let routes = GuideTools::rules();
        let mut request = ToolRequest {
            source: BUILTIN_SOURCE.into(),
            server_name: GuideTools::SOURCE.into(),
            tool_name: GuideTools::WRITE_RULE_TOOL_NAME.into(),
            arguments: json!({"source":"demo","model":"chat","revision":"r1"}),
        };
        assert!(routes.validate(&request).is_err());
        request.arguments["rule"] = json!(null);
        routes.validate(&request).unwrap();
        request.arguments["rule"] = json!({"kind":"when","cond":{"eq":["$ctx.name","chat"]},"then":[{"kind":"remove","path":"a"}]});
        routes.validate(&request).unwrap();
        request.arguments["rule"]["then"][0]["kind"] = json!("unknown");
        assert!(routes.validate(&request).is_err());
    }
}
