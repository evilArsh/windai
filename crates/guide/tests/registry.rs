use guide::{AppRegistry, GuideContributor, MOD_GUIDE, RULE_GUIDE};
use module::{ModPackage, ResourceProvider, ResourceRegistry, ResourceSnapshot};
use std::sync::Arc;

struct AssetsProvider;

impl ResourceProvider for AssetsProvider {
    fn resource_type(&self) -> &str {
        "assets"
    }

    fn default_root(&self) -> &'static str {
        "assets"
    }

    fn load(&self, _package: &ModPackage) -> ResourceSnapshot {
        ResourceSnapshot::absent()
    }
}

struct Assets;

#[tools::tool_router(host, source = "assets")]
impl Assets {
    #[tools::tool(description = "List available files.")]
    fn files(&self) -> Vec<String> {
        Vec::new()
    }
}

impl GuideContributor for Assets {
    fn register(&self, registry: &mut AppRegistry) -> guide::Result<()> {
        registry.register_host(Arc::new(Assets))?;
        registry.register_page(
            "assets",
            "Static files",
            ["Add files to the asset directory."],
        )?;
        registry.register_page("onboarding", "Getting started", ["Read the assets page."])
    }
}

#[tokio::test]
async fn third_party_providers_work_with_or_without_a_contributor() {
    let mut resources = ResourceRegistry::new();
    resources.register(Arc::new(AssetsProvider)).unwrap();
    let mut registry = AppRegistry::builtin(resources).unwrap();
    let spec = &registry.guides().read(MOD_GUIDE).unwrap().content;
    assert!(spec["manifest"]["properties"].get("name").is_some());
    assert_eq!(spec["roots"], serde_json::json!({"assets":"assets"}));
    assert!(registry.guides().read("assets").is_err());
    Assets.register(&mut registry).unwrap();
    assert_eq!(
        registry.guides().read("assets").unwrap().title,
        "Static files"
    );
    assert_eq!(
        registry.guides().read("onboarding").unwrap().content[0],
        "Read the assets page."
    );
    assert!(
        registry
            .register_page("assets", "Other", "replacement")
            .is_err()
    );
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, guides) = registry
        .open(module::AppDirs::under(tmp.path()), Default::default())
        .unwrap();
    assert_eq!(guides.index()["assets"], "Static files");
    assert_eq!(
        guides.read("assets").unwrap().content[0],
        "Add files to the asset directory."
    );
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let session = topic.open_session("first").await.unwrap();
    let router = session.router().await.unwrap();
    assert!(
        router
            .route_views()
            .iter()
            .any(|entry| entry.id.host_source == "assets" && entry.id.tool_name == "files")
    );
    app.shutdown().await;
}

#[test]
fn the_model_supplies_context_and_the_rule_example_runs() {
    let registry = AppRegistry::builtin(module_builtin::registry()).unwrap();
    let guides = registry.guides();
    let syntax = &guides.read(RULE_GUIDE).unwrap().content;
    assert_eq!(
        syntax["syntax"],
        schemars::schema_for!(rule::Rule).to_value()
    );
    let rule: rule::Rule = serde_json::from_value(syntax["example"].clone()).unwrap();
    let mut body = serde_json::json!({});
    rule.compile()
        .unwrap()
        .apply(&mut body, &Default::default())
        .unwrap();
    assert_eq!(body, serde_json::json!({"stream":true}));
    assert!(syntax.get("$ctx").is_none());
    let models = &guides.read("models").unwrap().content;
    assert_eq!(models["rule_syntax"], RULE_GUIDE);
    let context = &models["$ctx"]["properties"];
    assert!(context.get("name").is_some());
    assert!(context.get("api_key").is_none());
}
