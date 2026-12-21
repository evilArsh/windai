use agent::router::CatalogQuery;
use guide::GuideRegistry;
use module::ResourceRegistry;
use std::sync::Arc;
use tempfile::TempDir;

use utils::dirs::AppDirs;

#[tokio::test]
async fn guide_management_tools_are_topic_scoped_and_shared_by_sessions() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let resources = ResourceRegistry::new();
    let registry = Arc::new(GuideRegistry::builtin(resources).unwrap());
    assert!(registry.page("models").is_none());
    let mut allocator = registry.open(dirs, Default::default()).unwrap();

    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let first = topic.open_session("first").await.unwrap();
    let second = topic.open_session("second").await.unwrap();
    let query = CatalogQuery {
        host_source: Some("guide".into()),
        ..Default::default()
    };
    for session in [first, second] {
        let catalog = session.router().await.unwrap().catalog(&query);
        assert!(catalog.tools.iter().any(|tool| tool.id.tool_name == "read"));
        assert!(
            catalog
                .tools
                .iter()
                .any(|tool| tool.id.tool_name == "install")
        );
        assert!(
            !catalog
                .tools
                .iter()
                .any(|tool| tool.id.tool_name == "write_rule")
        );
        assert!(
            !catalog
                .hosts
                .iter()
                .any(|name| name == "mcp" || name == "skills")
        );
    }
    allocator.shutdown().await;
}

#[tokio::test]
async fn resource_pages_follow_each_topics_active_view() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let root = dirs.mod_root("demo");
    std::fs::create_dir_all(root.join("prompts")).unwrap();
    std::fs::write(
        root.join(module::MOD_MANIFEST),
        r#"{"name":"demo","version":"1","default_enabled":false}"#,
    )
    .unwrap();
    let file = root.join("prompts/style.md");
    std::fs::write(&file, "style").unwrap();
    let key = module::ResourceKey::new(
        module::ModId::new("demo").unwrap(),
        module_prompts::resource_type(),
        "style.md",
    )
    .unwrap();
    let mut registry = GuideRegistry::builtin(module_builtin::registry()).unwrap();
    registry
        .register_resource_page(key, "style", "Style guide", "Example")
        .unwrap();
    let registry = Arc::new(registry);
    let mut allocator = registry.open(dirs, Default::default()).unwrap();
    let first = allocator.create_topic("first", tmp.path()).await.unwrap();
    let other = allocator.create_topic("other", tmp.path()).await.unwrap();
    let view = registry.view(&first.runtime().await.unwrap().resources);
    let hidden = registry.view(&other.runtime().await.unwrap().resources);
    assert!(view.read("style").is_err());
    first.enable_mod("demo").await.unwrap();
    assert_eq!(view.index()["style"], "Style guide");
    assert!(hidden.read("style").is_err());
    first.disable_mod("demo").await.unwrap();
    assert!(!view.index().contains_key("style"));
    first.enable_mod("demo").await.unwrap();
    assert!(view.read("style").is_ok());
    std::fs::remove_file(file).unwrap();
    allocator.rescan().await.unwrap();
    assert!(view.read("style").is_err());
    allocator.shutdown().await;
}

#[tokio::test]
async fn plain_topic_keeps_the_direct_api_without_installing_guide_hosts() {
    let tmp = TempDir::new().unwrap();
    let mut allocator =
        topic::Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let session = topic.open_session("test").await.unwrap();
    assert!(
        session
            .router()
            .await
            .unwrap()
            .catalog(&Default::default())
            .hosts
            .is_empty()
    );
    assert_eq!(
        topic.runtime().await.unwrap().environment().topic_id,
        "work"
    );
    allocator.shutdown().await;
}
