use crate::{GuideRegistry, Result};
use module::{MOD_MANIFEST, Manifest, ResourceTypeId};
use rule::{Operation, Rule};
use schemars::{Schema, schema_for};
use serde::Serialize;
use std::collections::BTreeMap;

pub const MOD_GUIDE: &str = "mods";
pub const RULE_GUIDE: &str = "rules";

#[derive(Serialize)]
struct ModGuide {
    file: &'static str,
    manifest: Schema,
    roots: BTreeMap<ResourceTypeId, &'static str>,
    workflow: &'static [&'static str],
}

#[derive(Serialize)]
struct RuleGuide {
    syntax: Schema,
    example: Rule,
}

#[derive(Serialize)]
struct ModelGuide {
    provider: Schema,
    rule_syntax: &'static str,
    #[serde(rename = "$ctx")]
    context: Schema,
    workflow: &'static [&'static str],
}

pub fn register(registry: &mut GuideRegistry) -> Result<()> {
    let roots = registry
        .resources()
        .iter()
        .map(|p| (p.resource_type(), p.default_root()))
        .collect();
    let manifest = ModGuide {
        file: MOD_MANIFEST,
        manifest: schema_for!(Manifest),
        roots,
        workflow: &[
            "Use the resource type as the guide page ID when available. File paths are relative to the Mod root.",
            "For updates, read the current revision and send only changed files. Omitted files are preserved.",
            "Preview changes before installing or updating. Shared files affect every topic that enables this Mod.",
            "Enable the Mod separately in the current topic.",
        ],
    };
    registry.register_page(MOD_GUIDE, "Mod format", manifest)?;
    registry.register_page(
        RULE_GUIDE,
        "Rule syntax",
        RuleGuide {
            syntax: schema_for!(Rule),
            example: Rule::Many(vec![Operation::Set {
                path: "stream".into(),
                value: true.into(),
            }]),
        },
    )?;
    let models = module_models::resource_type();
    if registry.resources().get(&models).is_some() {
        let guide = ModelGuide {
            provider: schema_for!(module_models::ProviderFile),
            rule_syntax: RULE_GUIDE,
            context: schemars::generate::SchemaSettings::default()
                .for_serialize()
                .into_generator()
                .into_root_schema_for::<ai::Model>(),
            workflow: &[
                "Each model's rule field uses the rule syntax. The selected model supplies $ctx.",
                "Read the rule and revision, validate the proposed rule, then preview it on a sample request.",
                "Write with the same revision. Explicit null removes the rule.",
            ],
        };
        registry.register_page(models.as_str(), "Model provider JSON", guide)?;
    }
    let mcp = module_mcp::resource_type();
    if registry.resources().get(&mcp).is_some() {
        registry.register_page(
            mcp.as_str(),
            module_mcp::SERVERS_FILE,
            schema_for!(module_mcp::ServersFile),
        )?;
    }
    let prompts = module_prompts::resource_type();
    if registry.resources().get(&prompts).is_some() {
        registry.register_page(
            prompts.as_str(),
            "Prompt file extensions",
            module_prompts::EXTENSIONS,
        )?;
    }
    let skills = module_skills::resource_type();
    if registry.resources().get(&skills).is_some() {
        let format = format!(
            "Each directory contains a {} with name and description in YAML front matter followed by instructions.",
            module_skills::SKILL_FILE
        );
        registry.register_page(skills.as_str(), "Skill directories", format)?;
    }
    Ok(())
}
